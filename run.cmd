@echo off
rem Build neu can roi mo PartitionForge. Tuy chon: -Test, -BuildOnly, -SetupRust, -Release (xem scripts\run.ps1)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\run.ps1" %*
set "code=%errorlevel%"
if not "%code%"=="0" pause
exit /b %code%
