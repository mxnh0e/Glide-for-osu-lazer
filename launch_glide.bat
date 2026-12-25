@echo off
:: ================================================================
:: Glide for osu!lazer - one-click launcher (Rust rebuild)
::
:: Tosu is built into glide.exe: when nothing answers on port 24050,
:: glide.exe unpacks its built-in Tosu and starts it by itself.
::
:: EDIT THIS PATH if your install is elsewhere:
::   OSU_EXE    -> your osu!.exe  (known: C:\Users\apurv\AppData\Local\osulazer\osu!.exe)
::
:: Controls:
::   Q = start the bot (perfect run, or the exact counts entered in Glide)
::   W = stop the bot
::   F8 = show / hide the click-through overlay (also the Overlay button)
:: ================================================================

setlocal disabledelayedexpansion

echo ============================================
echo  Glide for osu!lazer - one-click launcher
echo ============================================
echo.

:: --- Paths (edit if needed) ---
set "OSU_EXE=C:\Users\apurv\AppData\Local\osulazer\osu!.exe"

if not exist "%OSU_EXE%" (
    echo [X] osu!.exe not found at:
    echo     %OSU_EXE%
    echo.
    echo     Edit launch_glide.bat and fix OSU_EXE.
    pause
    exit /b 1
)
echo [OK] Found osu! at %OSU_EXE%

set "GLIDE_EXE=%~dp0glide-rs\target\release\glide.exe"

if not exist "%GLIDE_EXE%" (
    echo [X] glide.exe not found at:
    echo     %GLIDE_EXE%
    echo.
    echo     Build it first:
    echo       cd /d "%~dp0glide-rs"
    echo       cargo build --release -p glide-app
    pause
    exit /b 1
)
echo [OK] Found Glide at %GLIDE_EXE%

:: --- 1. Start osu! (skip if it is already running) ---
tasklist /FI "IMAGENAME eq osu!.exe" 2>nul | find /I "osu!.exe" >nul
if errorlevel 1 (
    echo [*] Starting osu!...
    start "" "%OSU_EXE%"
) else (
    echo [OK] osu! is already running.
)

:: --- 2. Start Glide (it starts its built-in Tosu on localhost:24050 when needed) ---
echo [*] Starting Glide for osu!lazer...
cd /d "%~dp0"
start "" "%GLIDE_EXE%"

echo.
echo ============================================
echo  All started!
echo   - osu!                : running
echo   - Glide for osu!lazer : running (glide.exe, Tosu built in)
echo.
echo  NEXT STEP:
echo   1. Pick osu!, osu!taiko, osu!catch or osu!mania with the tabs on
echo      the left of Glide, then hover a map in osu!.
echo   2. Optional: type the target counts in Glide to preview
echo      accuracy, PP and grade. Blank = perfect run.
echo   3. In osu!, when the music starts press Q to start the bot
echo      (W stops it at any time).
echo   4. F8 shows / hides the click-through overlay (left side).
echo ============================================
pause
