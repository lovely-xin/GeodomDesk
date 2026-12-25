@echo off
setlocal
title GeodomDesk - local connection check
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -File "%~dp0Test-GeodomDeskRoute.ps1" -Panel
set "check_result=%errorlevel%"
if not "%check_result%"=="0" echo Check stopped. See the message above.
pause
exit /b %check_result%
