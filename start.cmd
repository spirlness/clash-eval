@echo off
setlocal enabledelayedexpansion
chcp 65001 >nul
cd /d "%~dp0"
title clash-eval 快捷控制台

if not "%~1"=="" (
    set "DIRECT=1"
    set "CHOICE=%~1"
    goto :dispatch
)
set "DIRECT=0"

:menu
cls
echo ============================================================
echo                  clash-eval 快捷控制台
echo ============================================================
call :check_bin
if "!HAS_BIN!"=="0" (
    echo [警告] 未找到编译好的 cnodes.exe！
    echo        请先按 [B] 一键编译正式版 Release 二进制。
    echo ------------------------------------------------------------
)
echo   [1] 一键维护并下发（推荐：高并发更新手机 + 电脑端）
echo   [2] 仅更新手机端（高并发，电脑端仅预览）
echo   [3] 查看当前状态与计划任务
echo   [4] 启动 / 重启手机订阅服务
echo   [5] 续跑上次未完成维护（含下发电脑端）
echo   [6] 查看最近 5 次历史与环境自检
if "!HAS_BIN!"=="0" (
    echo   [B] 编译正式版 Release 二进制
)
echo   [0] 退出
echo ============================================================
set "CHOICE="
set /p "CHOICE=请输入选项编号并回车（直接回车默认 [1]）: "
if "!CHOICE!"=="" set "CHOICE=1"

:dispatch
set "EXIT_CODE=0"
if /i "!CHOICE!"=="0" exit /b 0
if /i "!CHOICE!"=="1" goto :opt1
if /i "!CHOICE!"=="2" goto :opt2
if /i "!CHOICE!"=="3" goto :opt3
if /i "!CHOICE!"=="4" goto :opt4
if /i "!CHOICE!"=="5" goto :opt5
if /i "!CHOICE!"=="6" goto :opt6
if /i "!CHOICE!"=="b" goto :optb
echo.
echo [错误] 无效选项: !CHOICE!
if "!DIRECT!"=="1" exit /b 2
pause
goto :menu

:opt1
echo.
echo ^>^> 执行: cnodes maintain --throughput --apply
call "%~dp0cnodes.cmd" maintain --throughput --apply
set "EXIT_CODE=!ERRORLEVEL!"
goto :after_action

:opt2
echo.
echo ^>^> 执行: cnodes maintain --throughput
call "%~dp0cnodes.cmd" maintain --throughput
set "EXIT_CODE=!ERRORLEVEL!"
goto :after_action

:opt3
echo.
echo ^>^> 执行: cnodes status ^& ops status
call "%~dp0cnodes.cmd" status
set "EXIT_CODE=!ERRORLEVEL!"
echo.
call "%~dp0cnodes.cmd" ops status
if !ERRORLEVEL! neq 0 if !EXIT_CODE! equ 0 set "EXIT_CODE=!ERRORLEVEL!"
goto :after_action

:opt4
echo.
echo ^>^> 检查并重启手机订阅服务...
powershell -NoProfile -Command "$task = Get-ScheduledTask -TaskName 'cnodes-serve' -ErrorAction SilentlyContinue; if ($task) { Write-Host '检测到计划任务 cnodes-serve，正在重启...'; Stop-ScheduledTask -TaskName 'cnodes-serve' -ErrorAction SilentlyContinue; Start-Sleep -Seconds 1; Get-Process cnodes -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep -Seconds 1; Start-ScheduledTask -TaskName 'cnodes-serve'; Start-Sleep -Seconds 2; & '%~dp0cnodes.cmd' status; exit $LASTEXITCODE } else { exit 42 }"
set "PS_RC=!ERRORLEVEL!"
if "!PS_RC!"=="42" (
    echo 未检测到 cnodes-serve 计划任务，改为前台启动订阅服务（按 Ctrl+C 停止）...
    call "%~dp0cnodes.cmd" serve
    set "EXIT_CODE=!ERRORLEVEL!"
) else (
    set "EXIT_CODE=!PS_RC!"
)
goto :after_action

:opt5
echo.
echo ^>^> 执行: cnodes resume --apply
call "%~dp0cnodes.cmd" resume --apply
set "EXIT_CODE=!ERRORLEVEL!"
goto :after_action

:opt6
echo.
echo ^>^> 执行: cnodes history --last 5 ^& doctor
call "%~dp0cnodes.cmd" history --last 5
set "EXIT_CODE=!ERRORLEVEL!"
echo.
call "%~dp0cnodes.cmd" doctor
if !ERRORLEVEL! neq 0 if !EXIT_CODE! equ 0 set "EXIT_CODE=!ERRORLEVEL!"
goto :after_action

:optb
echo.
echo ^>^> 编译正式版: cargo build --locked --release --manifest-path rust\Cargo.toml
cargo build --locked --release --manifest-path "%~dp0rust\Cargo.toml"
set "EXIT_CODE=!ERRORLEVEL!"
goto :after_action

:after_action
echo.
if "!EXIT_CODE!"=="0" (
    echo [完成] 操作成功结束（退出码 0）。
) else (
    echo [提示] 操作结束，退出码: !EXIT_CODE!
)
if "!DIRECT!"=="1" exit /b !EXIT_CODE!
echo.
pause
goto :menu

:check_bin
set "HAS_BIN=0"
if not "%CNODES_EXE%"=="" if exist "%CNODES_EXE%" set "HAS_BIN=1"
if exist "%~dp0rust\target\release\cnodes.exe" set "HAS_BIN=1"
if exist "%~dp0rust\target\debug\cnodes.exe" set "HAS_BIN=1"
exit /b 0
