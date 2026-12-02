@echo off
setlocal EnableExtensions DisableDelayedExpansion

set "exit_code=1"
if exist "%~dp0lineage2-ig.exe" goto :bundle
if exist "%~dp0stage1-adapter.csv" goto :bundle
pushd "%~dp0..\.." || goto :project_missing
set "fixture_dir=ig\fixtures"
where cargo.exe >nul 2>&1
if errorlevel 1 (
    echo FAIL: cargo.exe is missing from PATH. Install the Rust toolchain and try again.
    goto :leave_project
)
cargo.exe test --quiet --locked --offline --manifest-path "ig\rust\Cargo.toml"
if errorlevel 1 goto :tests_failed
goto :run_scenarios

:bundle
pushd "%~dp0" || goto :project_missing
set "fixture_dir=."
if not exist ".\lineage2-ig.exe" goto :bundle_missing
if not exist ".\session-tests.exe" goto :bundle_missing
".\session-tests.exe"
if errorlevel 1 goto :tests_failed

:run_scenarios
set "run_dir=runs\stage1-replay\%RANDOM%-%RANDOM%-%RANDOM%"
if exist "%run_dir%\." (
    echo FAIL: the run directory already exists. Start a new run.
    goto :leave_project
)

set "fixtures=existing create adapter wire-existing wire-create"
for %%F in (%fixtures%) do (
    mkdir "%run_dir%\%%F" || goto :log_directory_failed
)
echo Logs: "%CD%\%run_dir%"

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
echo FAIL: incomplete kit. Extract the entire archive and try again.
goto :leave_project

:tests_failed
echo FAIL: session tests failed. See the first failing test above.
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
if "%fixture_dir%"=="." goto :run_binary
cargo.exe run --quiet --locked --offline --manifest-path "ig\rust\Cargo.toml" -- stage1-replay "%fixture_dir%\stage1-%~1.csv" "%run_dir%\%~1\debug.log"
exit /b %errorlevel%

:run_binary
".\lineage2-ig.exe" stage1-replay "%fixture_dir%\stage1-%~1.csv" "%run_dir%\%~1\debug.log"
exit /b %errorlevel%
