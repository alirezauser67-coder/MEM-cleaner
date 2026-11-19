@echo off
setlocal

cargo build --release
if errorlevel 1 exit /b 1

if not exist bin mkdir bin
copy /Y target\release\memreduct.exe bin\memreduct.exe >nul

echo Built: bin\memreduct.exe
endlocal
