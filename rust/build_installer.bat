@echo off
rem Builds the Rust app and its installer: ..\build\installer\CloudIPTV_Rust_Setup.exe
setlocal
pushd "%~dp0"

cargo build --release || goto :fail

rem libmpv comes with the Flutter build; build it once, or drop the DLL in by hand.
if not exist "target\release\libmpv-2.dll" (
  copy /y "..\build\windows\x64\runner\Release\libmpv-2.dll" "target\release\" >nul || (
    echo libmpv-2.dll not found. Put it in rust\target\release.
    goto :fail
  )
)
rem A clean Windows may lack the VC++ runtime. Copied once: a running build
rem has them loaded, so copying over them fails.
for %%f in (msvcp140.dll vcruntime140.dll vcruntime140_1.dll) do (
  if not exist "target\release\%%f" copy /y "%SystemRoot%\System32\%%f" "target\release\" >nul || goto :fail
)

for /f "tokens=2 delims=: " %%v in ('findstr /b "version:" ..\pubspec.yaml') do set "VERSION=%%v"
for /f "delims=+" %%v in ("%VERSION%") do set "VERSION=%%v"

if not defined ISCC for /f "delims=" %%i in ('where iscc 2^>nul') do set "ISCC=%%i"
if not defined ISCC if exist "%ProgramFiles(x86)%\Inno Setup 6\ISCC.exe" set "ISCC=%ProgramFiles(x86)%\Inno Setup 6\ISCC.exe"
if not defined ISCC if exist "%ProgramFiles%\Inno Setup 6\ISCC.exe" set "ISCC=%ProgramFiles%\Inno Setup 6\ISCC.exe"
if not defined ISCC if exist "%LocalAppData%\Programs\Inno Setup 6\ISCC.exe" set "ISCC=%LocalAppData%\Programs\Inno Setup 6\ISCC.exe"
if not defined ISCC (
  echo Inno Setup 6 not found. Install it with: winget install JRSoftware.InnoSetup
  goto :fail
)

"%ISCC%" /DAppVersion=%VERSION% installer.iss || goto :fail

echo.
echo Installer ready: build\installer\CloudIPTV_Rust_Setup.exe
popd
exit /b 0

:fail
echo Build failed.
popd
exit /b 1
