@echo off
rem cnodes entry point: prefer local Rust build, fall back to release-root binary.
setlocal
cd /d "%~dp0"
set "EXE=%~dp0rust\target\release\cnodes.exe"
if not exist "%EXE%" set "EXE=%~dp0cnodes.exe"
if not exist "%EXE%" set "EXE=%~dp0rust\target\debug\cnodes.exe"
if not "%CNODES_EXE%"=="" set "EXE=%CNODES_EXE%"
if not exist "%EXE%" (
  echo [cnodes] Rust binary not found.
  echo [cnodes] Build it first: cargo build --locked --release --manifest-path rust\Cargo.toml
  echo [cnodes] Or place cnodes.exe next to cnodes.cmd when using a release archive.
  exit /b 1
)
"%EXE%" %*
exit /b %ERRORLEVEL%
