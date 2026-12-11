@echo off
rem cnodes entry point: run the Rust CLI built under rust\target.
setlocal
cd /d "%~dp0"
set "EXE=%~dp0rust\target\release\cnodes.exe"
if not exist "%EXE%" set "EXE=%~dp0rust\target\debug\cnodes.exe"
if not "%CNODES_EXE%"=="" set "EXE=%CNODES_EXE%"
if not exist "%EXE%" (
  echo [cnodes] Rust binary not found.
  echo [cnodes] Build it first: cargo build --locked --release --manifest-path rust\Cargo.toml
  exit /b 1
)
"%EXE%" %*
exit /b %ERRORLEVEL%
