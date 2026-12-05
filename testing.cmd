@echo off
rem Runs testing.ps1 (Windows blocks .ps1 files by default). See testing.ps1.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0testing.ps1" %*
