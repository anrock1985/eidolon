$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[Windows.Forms.Application]::EnableVisualStyles()

$executable = $env:LINEAGE2_IG_EXE
$appDirectory = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Lineage2IG'
$variant = [IO.Path]::GetFileNameWithoutExtension($executable)
$settings = Join-Path $appDirectory "$variant-client.txt"
$utf8 = [Text.UTF8Encoding]::new($false)

$form = [Windows.Forms.Form]::new()
$form.Text = 'Lineage II IG - ' + $variant
$form.ClientSize = [Drawing.Size]::new(650, 220)
$form.StartPosition = 'CenterScreen'
$form.FormBorderStyle = 'FixedDialog'
$form.MaximizeBox = $false
$form.Font = [Drawing.Font]::new('Segoe UI', 10)

$label = [Windows.Forms.Label]::new()
$label.Text = 'Клиент Interlude для LS [x10]'
$label.SetBounds(20, 15, 605, 26)

$path = [Windows.Forms.TextBox]::new()
$path.ReadOnly = $true
$path.SetBounds(20, 48, 455, 28)
if ([IO.File]::Exists($settings)) {
    $path.Text = [IO.File]::ReadAllText($settings, $utf8)
}

$browse = [Windows.Forms.Button]::new()
$browse.Text = 'Выбрать файл…'
$browse.SetBounds(485, 46, 145, 31)

$run = [Windows.Forms.Button]::new()
$run.Text = 'Запустить'
$run.SetBounds(20, 93, 130, 34)

$status = [Windows.Forms.Label]::new()
$status.SetBounds(20, 140, 610, 65)
$status.Text = 'Доступна проверка запуска клиента. Игровое подключение к LS [x10] ещё не подключено.'

$browse.Add_Click({
    $dialog = [Windows.Forms.OpenFileDialog]::new()
    try {
        $dialog.Filter = 'Программы Windows (*.exe)|*.exe'
        $dialog.CheckFileExists = $true
        if ($dialog.ShowDialog($form) -eq [Windows.Forms.DialogResult]::OK) {
            [IO.Directory]::CreateDirectory($appDirectory) | Out-Null
            [IO.File]::WriteAllText($settings, $dialog.FileName, $utf8)
            $path.Text = $dialog.FileName
            $status.Text = 'Файл выбран. Можно запустить клиент.'
        }
    } catch {
        $status.Text = 'ERR-IG-003 — не удалось сохранить путь. ' + $_.Exception.Message
    } finally {
        $dialog.Dispose()
    }
})

$timer = [Windows.Forms.Timer]::new()
$timer.Interval = 100
$timer.Add_Tick({
    if (-not $script:worker.HasExited) {
        return
    }
    $timer.Stop()
    try {
        if ($script:worker.ExitCode -eq 0) {
            $status.Text = 'Окно клиента найдено. ' + $script:output.Result.Trim()
        } else {
            $status.Text = $script:errors.Result.Trim()
            if (-not $status.Text) {
                $status.Text = 'ERR-IG-004 — проверка запуска клиента завершилась с ошибкой.'
            }
        }
    } finally {
        $script:worker.Dispose()
        $script:worker = $null
        $browse.Enabled = $true
        $run.Enabled = $true
    }
})

$run.Add_Click({
    if (-not [IO.File]::Exists($path.Text)) {
        $status.Text = 'ERR-IG-003 — выберите существующий исполняемый файл клиента.'
        return
    }
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $executable
    $start.Arguments = 'launch "' + $settings + '"'
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.StandardOutputEncoding = $utf8
    $start.StandardErrorEncoding = $utf8
    $start.EnvironmentVariables.Remove('LINEAGE2_IG_EXE')
    $start.EnvironmentVariables.Remove('LINEAGE2_IG_UI')
    try {
        $script:worker = [Diagnostics.Process]::Start($start)
        $script:output = $script:worker.StandardOutput.ReadToEndAsync()
        $script:errors = $script:worker.StandardError.ReadToEndAsync()
        $browse.Enabled = $false
        $run.Enabled = $false
        $status.Text = 'Запускаем клиент и ждём его окно…'
        $timer.Start()
    } catch {
        $status.Text = 'ERR-IG-004 — не удалось запустить проверку. ' + $_.Exception.Message
    }
})

$form.Add_FormClosing({
    param($sender, $eventArgs)
    if ($timer.Enabled) {
        $eventArgs.Cancel = $true
        $status.Text = 'Дождитесь завершения проверки запуска.'
    }
})
$form.Controls.AddRange(@($label, $path, $browse, $run, $status))
try {
    [void]$form.ShowDialog()
} finally {
    $timer.Dispose()
    $form.Dispose()
}
