@echo off
setlocal
set "CNODES_EXE=%~dp0rust\target\candidate\release\cnodes.exe"
if not exist "%CNODES_EXE%" (
  echo [cnodes] Run .\rust\check.ps1 -Suite Full to build the candidate.
  exit /b 1
)
"%~dp0cnodes.cmd" %*
