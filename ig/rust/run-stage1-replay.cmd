@echo off
setlocal EnableExtensions DisableDelayedExpansion

set "exit_code=1"
pushd "%~dp0..\.." || goto :project_missing

where cargo.exe >nul 2>&1
if errorlevel 1 (
    echo FAIL: cargo.exe is missing from PATH. Install the Rust toolchain and try again.
    goto :leave_project
)

set "run_dir=runs\stage1-replay\%RANDOM%-%RANDOM%-%RANDOM%"
if exist "%run_dir%\." (
    echo FAIL: the run directory already exists. Start a new run.
    goto :leave_project
)

mkdir "%run_dir%\existing" || goto :log_directory_failed
mkdir "%run_dir%\create" || goto :log_directory_failed
echo Logs: "%CD%\%run_dir%"

set "exit_code=0"
call :run_fixture existing
if errorlevel 1 set "exit_code=1"
call :run_fixture create
if errorlevel 1 set "exit_code=1"

if "%exit_code%"=="0" (
    echo PASS: both offline scenarios completed.
) else (
    echo FAIL: check the messages above and the available debug.log files.
)
goto :leave_project

:log_directory_failed
echo FAIL: unable to create "%CD%\%run_dir%".

:leave_project
popd
goto :finish

:project_missing
echo FAIL: unable to open the project directory.

:finish
if /i not "%~1"=="/nopause" pause
exit /b %exit_code%

:run_fixture
echo Running %~1...
cargo.exe run --quiet --locked --manifest-path "ig\rust\Cargo.toml" -- stage1-replay "ig\fixtures\stage1-%~1.csv" "%run_dir%\%~1\debug.log"
exit /b %errorlevel%
