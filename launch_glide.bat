@echo off
:: ================================================================
:: Glide for osu!lazer - universal one-click launcher
:: Auto-detects osu!lazer and Tosu, then starts the Glide bot.
::
:: Controls in-game:
::   Q = PERFECT mode (bot plays accurately)
::   E = IMPERFECT mode (random misses / timing mess-ups)
::   W = stop the bot
:: ================================================================

@echo off
setlocal enabledelayedexpansion

echo ============================================
echo  Glide for osu!lazer - one-click launcher
echo ============================================
echo.

:: --- Auto-detect osu!lazer ---
set "OSU_EXE="
for %%p in (
    "%LOCALAPPDATA%\osulazer\osu!.exe"
    "%LOCALAPPDATA%\osulazer\current\osu!.exe"
    "%ProgramFiles%\osu!\osu!.exe"
    "%ProgramFiles(x86)%\osu!\osu!.exe"
    "%USERPROFILE%\osu!\osu!.exe"
    "C:\osu!\osu!.exe"
) do (
    if exist "%%p" (
        set "OSU_EXE=%%p"
        goto :osu_found
    )
)

:osu_not_found
echo [!] Could not find osu!.exe automatically.
echo     Please edit launch_glide.bat and set OSU_EXE to your osu!lazer path.
pause
exit /b 1

:osu_found
echo [*] Found osu! at %OSU_EXE%

:: --- Auto-detect Tosu ---
set "TOSU_EXE="
for %%p in (
    "%USERPROFILE%\Downloads\tosu\tosu.exe"
    "%LOCALAPPDATA%\Programs\tosu\tosu.exe"
    "%ProgramFiles%\tosu\tosu.exe"
    "%ProgramFiles(x86)%\tosu\tosu.exe"
    "%USERPROFILE%\tosu\tosu.exe"
    "C:\tosu\tosu.exe"
    "%CD%\tosu.exe"
) do (
    if exist "%%p" (
        set "TOSU_EXE=%%p"
        goto :tosu_found
    )
)

echo [!] Could not find Tosu automatically.
echo     Download Tosu from: https://github.com/tosuapp/tosu/releases
echo     Then edit launch_glide.bat and set TOSU_EXE to your tosu.exe path.
pause
exit /b 1

:tosu_found
echo [*] Found Tosu at %TOSU_EXE%

:: --- Set Glide directory ---
set "GLIDE_DIR=%~dp0"
set "GLIDE_EXE=mainV1.py"

if not exist "%GLIDE_DIR%%GLIDE_EXE%" (
    echo [!] mainV1.py not found next to this launcher.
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
set "READY=0"
for /L %%i in (1,1,40) do (
    curl -s http://127.0.0.1:24050/ >nul 2>&1
    if !errorlevel! equ 0 (
        set "READY=1"
        goto :tosu_ready
    )
    timeout /t 1 >nul
)
echo [!] Tosu did not respond on port 24050 after 40 seconds.
echo     Make sure Tosu is running and its WebSocket is enabled.
pause
exit /b 1

:tosu_ready
echo [*] Tosu is ready.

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
