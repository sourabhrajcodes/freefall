@echo off
setlocal
set "APP=%~dp0clients\target\release\freefall-app.exe"
if not exist "%APP%" (
    echo Build freefall-app in release mode first. 1>&2
    exit /b 1
)
if not defined FREEFALL_PYTHON if exist "%~dp0.venv\Scripts\python.exe" set "FREEFALL_PYTHON=%~dp0.venv\Scripts\python.exe"
if not defined FREEFALL_PYTHON if exist "%~dp0..\freefall\.venv\Scripts\python.exe" set "FREEFALL_PYTHON=%~dp0..\freefall\.venv\Scripts\python.exe"
rem Use this checkout even if Python comes from a sibling editable installation.
set "PYTHONPATH=%~dp0src"
set "PYTHONSAFEPATH=1"
start "" "%APP%"
