@echo off
setlocal
set PYTHONIOENCODING=utf-8
cd /d "%~dp0"
if "%CNODES_PYTHON%"=="" set CNODES_PYTHON=F:\conda\python.exe
if not exist "%CNODES_PYTHON%" set CNODES_PYTHON=python
"%CNODES_PYTHON%" -m cnodes %*
