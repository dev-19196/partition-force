@echo off
rem Dung WinPE cho PartitionForge: bam chuot phai, chon Run as administrator. Tham so nhu build-winpe.ps1.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build-winpe.ps1" %*
set "code=%errorlevel%"
pause
exit /b %code%
