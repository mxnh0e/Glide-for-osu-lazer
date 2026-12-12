@echo off
:: ================================================================
:: Glide for osu!lazer - one-click launcher
::
:: EDIT THESE PATHS if your install is elsewhere:
::   OSU_EXE    -> your osu!.exe  (known: C:\Users\apurv\AppData\Local\osulazer\osu!.exe)
::   TOSU_EXE   -> your tosu.exe  (known: C:\Users\apurv\Downloads\tosu\tosu.exe)
::
:: Controls in-game:
::   Q = PERFECT mode (bot plays accurately)
::   E = IMPERFECT mode (random misses / timing mess-ups)
::   W = stop the bot
:: ================================================================

setlocal disabledelayedexpansion

echo ============================================
echo  Glide for osu!lazer - one-click launcher
echo ============================================
echo.

:: --- Paths (edit if needed) ---
set "OSU_EXE=C:\Users\apurv\AppData\Local\osulazer\osu!.exe"
set "TOSU_EXE=C:\Users\apurv\Downloads\tosu\tosu.exe"

if not exist "%OSU_EXE%" (
    echo [X] osu!.exe not found at:
    echo     %OSU_EXE%
    echo.
    echo     Edit launch_glide.bat and fix OSU_EXE.
    pause
    exit /b 1
)
echo [OK] Found osu! at %OSU_EXE%

if not exist "%TOSU_EXE%" (
    echo [X] Tosu not found at:
    echo     %TOSU_EXE%
    echo.
    echo     Download Tosu: https://github.com/tosuapp/tosu/releases
    echo     Then edit launch_glide.bat and fix TOSU_EXE.
    pause
    exit /b 1
)
echo [OK] Found Tosu at %TOSU_EXE%

set "GLIDE_DIR=%~dp0"
set "GLIDE_EXE=mainV1.py"

if not exist "%GLIDE_DIR%%GLIDE_EXE%" (
    echo [X] mainV1.py not found next to this launcher.
    pause
    exit /b 1
)

:: --- 1. Start osu! ---
echo [*] Starting osu!...
start "" "%OSU_EXE%"

:: --- 2. Start Tosu ---
echo [*] Starting Tosu (WebSocket on localhost:24050)...
start "" "%TOSU_EXE%"

:: --- 3. Wait for Tosu WebSocket ---
echo [*] Waiting for Tosu to be ready (localhost:24050)...
for /L %%i in (1,1,40) do (
    curl -s http://127.0.0.1:24050/ >nul 2>&1
    if errorlevel 0 (
        goto :tosu_ready
    )
    timeout /t 1 >nul
)
echo [X] Tosu did not respond on port 24050 after 40 seconds.
echo     Make sure Tosu is running and its WebSocket is enabled.
pause
exit /b 1

:tosu_ready
echo [OK] Tosu is ready.

:: --- 4. Start Glide ---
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

