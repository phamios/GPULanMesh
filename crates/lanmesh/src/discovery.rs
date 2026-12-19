//! Zero-config LAN discovery: signed UDP beacons to every interface's broadcast
//! address (plus optional unicast `static_peers` for networks without broadcast).

use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use lanmesh_proto::{Beacon, DISCOVERY_PORT};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use crate::node::{now_ms, Node, Peer};

fn socket() -> Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(all(unix, not(target_os = "solaris")))]
    s.set_reuse_port(true)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT)).into())?;
    Ok(UdpSocket::from_std(s.into())?)
}

/// Directed broadcast for every up IPv4 interface + limited broadcast.
fn broadcast_targets(static_peers: &[String]) -> Vec<SocketAddr> {
    let mut set: HashSet<SocketAddr> = HashSet::new();
    set.insert(SocketAddr::from((Ipv4Addr::BROADCAST, DISCOVERY_PORT)));
    if let Ok(ifs) = if_addrs::get_if_addrs() {
        for i in ifs {
            if let if_addrs::IfAddr::V4(v4) = i.addr {
                if v4.ip.is_loopback() {
                    continue;
                }
                if let Some(b) = v4.broadcast {
                    set.insert(SocketAddr::from((b, DISCOVERY_PORT)));
                }
            }
        }
    }
    for p in static_peers {
        if let Ok(sa) = p.parse::<SocketAddr>() {
            set.insert(sa);
        } else if let Ok(ip) = p.parse::<IpAddr>() {
            set.insert(SocketAddr::new(ip, DISCOVERY_PORT));
        }
    }
    set.into_iter().collect()
}

/// Local IPv4 addresses, for the dashboard / Claude Code setup hints.
pub fn local_ipv4s() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .map(|ifs| {
            ifs.into_iter()
                .filter_map(|i| match i.addr {
                    if_addrs::IfAddr::V4(v) if !v.ip.is_loopback() && !v.ip.is_link_local() => {
                        Some(v.ip)
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

pub async fn run(node: Arc<Node>) -> Result<()> {
    let sock = Arc::new(socket()?);
    tracing::info!(
        "discovery on udp/{DISCOVERY_PORT}, cluster `{}`",
        node.cfg.cluster
    );

    // Sender.
    {
        let node = node.clone();
        let sock = sock.clone();
        tokio::spawn(async move {
            let mut tick =
                tokio::time::interval(Duration::from_millis(node.cfg.beacon_interval_ms.max(500)));
            let mut targets = Vec::new();
            let mut targets_at = Instant::now() - Duration::from_secs(3600);
            loop {
                tick.tick().await;
                if targets_at.elapsed() > Duration::from_secs(30) {
                    targets = broadcast_targets(&node.cfg.static_peers);
                    targets_at = Instant::now();
                }
                let payload = node.beacon().await.encode();
                for t in &targets {
                    if let Err(e) = sock.send_to(&payload, t).await {
                        tracing::trace!("beacon to {t}: {e}");
                    }
                }
            }
        });
    }

    // Reaper.
    {
        let node = node.clone();
        tokio::spawn(async move {
            let ttl = Duration::from_millis(node.cfg.beacon_interval_ms * 4 + 3000);
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let mut peers = node.peers.write().await;
                peers.retain(|id, p| {
                    let keep = p.last_seen.elapsed() < ttl;
                    if !keep {
                        tracing::info!("peer lost: {} ({id}) @ {}", p.beacon.name, p.ip);
                    }
                    keep
                });
            }
        });
    }

    // Receiver.
    let mut buf = vec![0u8; 65_536];
    let mut warned: HashSet<IpAddr> = HashSet::new();
    loop {
        let (n, from) = match sock.recv_from(&mut buf).await {
            Ok(x) => x,
            Err(e) => {
                tracing::debug!("discovery recv: {e}");
                continue;
            }
        };
        let Some(b) = Beacon::decode(&buf[..n]) else {
            continue;
        };
        if b.node_id == node.node_id || b.cluster != node.cfg.cluster {
            continue;
        }
        if let Err(why) = b.verify(&node.cfg.secret, now_ms()) {
            if warned.insert(from.ip()) {
                tracing::warn!("ignoring beacon from {} ({}): {why}", from.ip(), b.name);
            }
            continue;
        }
        let mut peers = node.peers.write().await;
        if !peers.contains_key(&b.node_id) {
            tracing::info!(
                "peer joined: {} @ {} — {} threads, {} MiB RAM, {} GPU(s), sharing={}",
                b.name,
                from.ip(),
                b.caps.cpu_threads,
                b.caps.ram_total_mb,
                b.caps.gpus.len(),
                b.sharing
            );
        }
        peers.insert(
            b.node_id.clone(),
            Peer {
                ip: from.ip(),
                last_seen: Instant::now(),
                age_ms: 0,
                beacon: b,
            },
        );
    }
}

/// Periodic hardware refresh (free RAM / VRAM drift as models load).
pub async fn hw_refresh(node: Arc<Node>) {
    loop {
        {
            let mut probe = node.probe.lock().await;
            let load = probe.cpu_load();
            *node.cpu_load.write().await = load;
        }
        let caps = {
            let node = node.clone();
            tokio::task::spawn_blocking(move || {
                let mut probe = node.probe.blocking_lock();
                probe.detect()
            })
            .await
        };
        if let Ok(c) = caps {
            *node.caps.write().await = c;
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}
