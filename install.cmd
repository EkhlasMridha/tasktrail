@echo off
rem Installs TaskTrail: double-click, or run with install.ps1's options (e.g. -Uninstall).
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1" %*
