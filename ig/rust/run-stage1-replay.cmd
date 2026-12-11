@echo off
setlocal EnableExtensions DisableDelayedExpansion

set "exit_code=1"
if exist "%~dp0lineage2-ig.exe" goto :bundle
if exist "%~dp0stage1-adapter.csv" goto :bundle
pushd "%~dp0..\.." || goto :project_missing
set "fixture_dir=ig\fixtures"
goto :prepare_run

:bundle
pushd "%~dp0" || goto :project_missing
set "fixture_dir=."

:prepare_run
if not exist "logs\." mkdir "logs"
set "run_dir=logs\stage1-replay-%RANDOM%-%RANDOM%-%RANDOM%"
mkdir "%run_dir%" || goto :log_directory_failed
set "launch_log=%run_dir%\launcher.log"
echo Logs: "%CD%\%run_dir%"
call :log event=launcher_started fixture_dir=%fixture_dir%
if "%fixture_dir%"=="." goto :bundle_tests

where cargo.exe >nul 2>&1
if errorlevel 1 (
    call :log event=tests_failed reason=cargo_not_found
    echo FAIL: cargo.exe is missing from PATH. Install the Rust toolchain and try again.
    goto :leave_project
)
call :log event=tests_started
cargo.exe test --quiet --locked --offline --manifest-path "ig\rust\Cargo.toml" >"%run_dir%\tests.log" 2>&1
if errorlevel 1 goto :tests_failed
goto :run_scenarios

:bundle_tests
if not exist ".\lineage2-ig.exe" goto :bundle_missing
if not exist ".\session-tests.exe" goto :bundle_missing
call :log event=tests_started
".\session-tests.exe" >"%run_dir%\tests.log" 2>&1
if errorlevel 1 goto :tests_failed

:run_scenarios
call :log event=tests_passed
set "fixtures=existing create adapter wire-existing wire-create"
for %%F in (%fixtures%) do (
    mkdir "%run_dir%\%%F" || goto :log_directory_failed
)
set "exit_code=0"
for %%F in (%fixtures%) do (
    call :run_fixture %%F
    if errorlevel 1 set "exit_code=1"
)

if "%exit_code%"=="0" (
    echo PASS: session tests and all five offline scenarios completed.
) else (
    echo FAIL: check the messages above and the available debug.log files.
)
goto :leave_project

:bundle_missing
call :log event=launcher_error reason=incomplete_bundle
echo FAIL: incomplete kit. Extract the entire archive and try again.
goto :leave_project

:tests_failed
call :log event=tests_failed
if exist "%run_dir%\tests.log" type "%run_dir%\tests.log"
echo FAIL: session tests failed. See the first failing test above.
goto :leave_project

:log_directory_failed
if defined launch_log call :log event=launcher_error reason=log_directory
echo FAIL: unable to create "%CD%\%run_dir%".

:leave_project
if defined launch_log call :log event=launcher_finished exit_code=%exit_code%
popd
goto :finish

:project_missing
echo FAIL: unable to open the project directory.

:finish
if /i not "%~1"=="/nopause" pause
exit /b %exit_code%

:run_fixture
echo Running %~1...
call :log event=scenario_started name=%~1
if "%fixture_dir%"=="." goto :run_binary
cargo.exe run --quiet --locked --offline --manifest-path "ig\rust\Cargo.toml" -- stage1-replay "%fixture_dir%\stage1-%~1.csv" "%run_dir%\%~1\debug.log" >"%run_dir%\%~1\runner.log" 2>&1
set "scenario_exit_code=%errorlevel%"
goto :scenario_finished

:run_binary
".\lineage2-ig.exe" stage1-replay "%fixture_dir%\stage1-%~1.csv" "%run_dir%\%~1\debug.log" >"%run_dir%\%~1\runner.log" 2>&1
set "scenario_exit_code=%errorlevel%"

:scenario_finished
call :log event=scenario_finished name=%~1 exit_code=%scenario_exit_code%
exit /b %scenario_exit_code%

:log
>>"%launch_log%" echo %date% %time% %*
exit /b
