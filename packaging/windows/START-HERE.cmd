@echo off
setlocal
set "PDF=%~dp0demo.pdf"
if not "%~1"=="" set "PDF=%~1"
start "" "%~dp0freader.exe" "%PDF%"
exit /b 0
