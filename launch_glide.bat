@echo off
:: ================================================================
:: Glide for osu!lazer - one-click launcher
:: Starts osu!, Tosu, and the Glide bot (mainV1.py) in order.
:: After launching, press Q when the music starts to arm/sync.
:: Press W to stop at any time.
:: ================================================================

setlocal enabledelayedexpansion

:: --- Paths (edit if your install locations differ) ---
set "OSU_EXE=C:\Users\apurv\AppData\Local\osulazer\osu!.exe"
set "TOSU_EXE=C:\Users\apurv\Downloads\tosu\tosu.exe"
set "GLIDE_DIR=C:\Users\apurv\Downloads\osu-relax-v1.3.0"
set "GLIDE_EXE=mainV1.py"

echo ============================================
echo  osu autoplay (set 1) - one-click launcher
echo ============================================
echo.

:: --- 1. Start osu! ---
echo [*] Starting osu!...
if not exist "%OSU_EXE%" (
    echo [!] osu! not found at %OSU_EXE%
    echo     Edit this script and fix OSU_EXE.
    pause
    exit /b 1
)
start "" "%OSU_EXE%"

:: --- 2. Start Tosu ---
echo [*] Starting Tosu (WebSocket on localhost:24050)...
if not exist "%TOSU_EXE%" (
    echo [!] Tosu not found at %TOSU_EXE%
    echo     Edit this script and fix TOSU_EXE.
    pause
    exit /b 1
)
start "" "%TOSU_EXE%"

:: --- 3. Wait for Tosu WebSocket ---
echo [*] Waiting for Tosu to be ready (localhost:24050)...
set "READY=0"
for /L %%i in (1,1,30) do (
    curl -s http://127.0.0.1:24050/ >nul 2>&1
    if !errorlevel! equ 0 (
        set "READY=1"
        goto :tosu_ready
    )
    timeout /t 1 >nul
)
echo [!] Tosu did not respond on port 24050 after 30 seconds.
echo     Make sure Tosu is running and its WebSocket is enabled.
pause
exit /b 1

:tosu_ready
echo [*] Tosu is ready.

:: --- 4. Start Glide for osu!lazer (mainV1.py) ---
echo [*] Starting Glide for osu!lazer...
cd /d "%GLIDE_DIR%"
start pythonw "%GLIDE_EXE%"

echo.
echo ============================================
echo  All started!
echo   - osu!            : running
echo   - Tosu           : running (localhost:24050)
echo   - Glide for osu!lazer : running (mainV1.py)
echo.
echo  NEXT STEP:
echo   1. Load a map in osu!
echo   2. When the music starts:
echo      - press Q for PERFECT mode (accurate)
echo      - press E for IMPERFECT mode (random misses/mess-ups)
echo   3. Press W to stop at any time
echo ============================================
pause
