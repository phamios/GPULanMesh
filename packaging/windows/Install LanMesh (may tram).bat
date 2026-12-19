@echo off
rem Cai LanMesh tren may cho muon tai nguyen (worker).
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0setup.ps1" -Role worker
