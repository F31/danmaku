@echo off
chcp 65001 >nul
cd /d "%~dp0.."
title danmaku (Rust)

rem For WeChat Channels, open the debug browser first: scripts\启动调试浏览器.cmd

if not exist "target\release\danmaku.exe" (
  echo [error] target\release\danmaku.exe not found. Build it first:
  echo         cargo build --release -p danmaku-app
  pause
  exit /b 1
)

target\release\danmaku.exe %*