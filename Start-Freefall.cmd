@echo off
setlocal
set "APP="
if defined FREEFALL_APP set "APP=%FREEFALL_APP%"
if not defined APP if exist "%~dp0clients\target\release\freefall-app.exe" set "APP=%~dp0clients\target\release\freefall-app.exe"
if not defined APP if exist "%~dp0dist\freefall-app.exe" set "APP=%~dp0dist\freefall-app.exe"
if not defined APP if exist "%~dp0clients\target\aarch64-pc-windows-msvc\release\freefall-app.exe" set "APP=%~dp0clients\target\aarch64-pc-windows-msvc\release\freefall-app.exe"
if not defined APP (
    echo freefall-app.exe was not found. Build it first, for example: 1>&2
    echo   cargo build --locked --release --manifest-path clients\Cargo.toml -p freefall-windows --bin freefall-app --bin freefall-windows 1>&2
    echo or set FREEFALL_APP to the full path of freefall-app.exe. 1>&2
    exit /b 1
)
if not exist "%APP%" (
    echo FREEFALL_APP does not exist: "%APP%" 1>&2
    exit /b 1
)
if not defined FREEFALL_PYTHON if exist "%~dp0.venv\Scripts\python.exe" set "FREEFALL_PYTHON=%~dp0.venv\Scripts\python.exe"
if not defined FREEFALL_PYTHON if exist "%~dp0..\freefall\.venv\Scripts\python.exe" set "FREEFALL_PYTHON=%~dp0..\freefall\.venv\Scripts\python.exe"
rem Use this checkout even if Python comes from a sibling editable installation.
set "PYTHONPATH=%~dp0src"
set "PYTHONSAFEPATH=1"
start "" "%APP%"
