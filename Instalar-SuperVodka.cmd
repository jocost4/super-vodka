@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\install-supervodka.ps1" %*
set "EXIT_CODE=%ERRORLEVEL%"
if not "%EXIT_CODE%"=="0" (
    echo.
    echo [ERRO] A instalacao terminou com codigo %EXIT_CODE%.
    pause
)
exit /b %EXIT_CODE%
