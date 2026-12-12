@echo off
rem Double-click: elevates itself and runs setup.ps1 from this CD.
net session >nul 2>&1 || (powershell -NoProfile -Command "Start-Process -Verb RunAs -FilePath '%~f0'" & exit /b)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0setup.ps1"
