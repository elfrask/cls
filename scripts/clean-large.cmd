@echo off
REM Limpieza de builds grandes de CLS, preservando clx/clxr.
REM Uso: scripts\clean-large.cmd [--force] [--include-main] [--include-caches]
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0clean-large.ps1" %*
