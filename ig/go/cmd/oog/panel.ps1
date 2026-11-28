$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[Windows.Forms.Application]::EnableVisualStyles()

$form = [Windows.Forms.Form]::new()
$form.Text = 'Lineage II OOG - Go'
$form.ClientSize = [Drawing.Size]::new(680, 510)
$form.StartPosition = 'CenterScreen'
$form.Font = [Drawing.Font]::new('Segoe UI', 10)

function Add-Field($caption, $top) {
    $label = [Windows.Forms.Label]::new()
    $label.Text = $caption
    $label.SetBounds(18, $top, 105, 28)
    $field = [Windows.Forms.TextBox]::new()
    $field.SetBounds(128, $top, 400, 28)
    $form.Controls.AddRange(@($label, $field))
    return $field
}

$profile = Add-Field 'Профиль' 18
$profile.ReadOnly = $true
$account = Add-Field 'Логин' 58
$password = Add-Field 'Пароль' 98
$password.UseSystemPasswordChar = $true

$browse = [Windows.Forms.Button]::new()
$browse.SetBounds(540, 17, 120, 29)
$browse.Text = 'Выбрать…'
$run = [Windows.Forms.Button]::new()
$run.SetBounds(18, 140, 120, 34)
$run.Text = 'Запустить'
$stop = [Windows.Forms.Button]::new()
$stop.SetBounds(150, 140, 120, 34)
$stop.Text = 'Остановить'
$stop.Enabled = $false

$status = [Windows.Forms.Label]::new()
$status.SetBounds(18, 185, 635, 25)
$status.Text = 'Выберите профиль Interlude и введите данные учётной записи.'
$log = [Windows.Forms.TextBox]::new()
$log.SetBounds(18, 215, 642, 275)
$log.Multiline = $true
$log.ReadOnly = $true
$log.ScrollBars = 'Vertical'
$form.Controls.AddRange(@($browse, $run, $stop, $status, $log))

$labels = @{
    login = 'Авторизация'
    game = 'Подключение к игровому серверу'
    create = 'Создание персонажа'
    enter_world = 'Вход в мир'
    move = 'Короткое перемещение'
    select_target = 'Выбор цели'
    complete = 'Сценарий завершён'
}

$timer = [Windows.Forms.Timer]::new()
$timer.Interval = 100
$script:worker = $null
$script:stopped = $false

$browse.Add_Click({
    $dialog = [Windows.Forms.OpenFileDialog]::new()
    try {
        $dialog.Filter = 'Профиль JSON (*.json)|*.json'
        if ($dialog.ShowDialog($form) -eq [Windows.Forms.DialogResult]::OK) {
            $profile.Text = $dialog.FileName
        }
    } finally {
        $dialog.Dispose()
    }
})

$run.Add_Click({
    if (-not [IO.File]::Exists($profile.Text) -or -not $account.Text -or -not $password.Text) {
        $status.Text = 'ERR-OOG-001. Укажите профиль, логин и пароль.'
        return
    }
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = $env:L2_OOG_EXE
    $start.Arguments = '"' + $profile.Text + '"'
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.StandardOutputEncoding = [Text.Encoding]::UTF8
    $start.StandardErrorEncoding = [Text.Encoding]::UTF8
    $start.EnvironmentVariables['L2_OOG_ACCOUNT'] = $account.Text
    $start.EnvironmentVariables['L2_OOG_PASSWORD'] = $password.Text
    $start.EnvironmentVariables.Remove('L2_OOG_PANEL')
    try {
        $script:worker = [Diagnostics.Process]::Start($start)
        $script:nextLine = $script:worker.StandardOutput.ReadLineAsync()
        $script:errors = $script:worker.StandardError.ReadToEndAsync()
        $script:stopped = $false
        $log.Clear()
        $run.Enabled = $false
        $browse.Enabled = $false
        $stop.Enabled = $true
        $status.Text = 'Подключение…'
        $timer.Start()
    } catch {
        $status.Text = 'ERR-OOG-004. ' + $_.Exception.Message
    } finally {
        $start.EnvironmentVariables.Remove('L2_OOG_PASSWORD')
        $password.Clear()
    }
})

$stop.Add_Click({
    if ($script:worker -and -not $script:worker.HasExited) {
        $script:stopped = $true
        $script:worker.Kill()
    }
})
$timer.Add_Tick({
    try {
        for ($index = 0; $index -lt 100 -and $script:nextLine -and $script:nextLine.IsCompleted; $index++) {
            $line = $script:nextLine.GetAwaiter().GetResult()
            if ($null -eq $line) {
                $script:nextLine = $null
                break
            }
            $event = $line | ConvertFrom-Json
            if ($labels.ContainsKey($event.stage)) {
                $status.Text = $labels[$event.stage]
            }
            if ($log.TextLength -gt 32000) {
                $log.Clear()
            }
            $log.AppendText($line + [Environment]::NewLine)
            $script:nextLine = $script:worker.StandardOutput.ReadLineAsync()
        }
        if (-not $script:worker.HasExited -or $script:nextLine -or -not $script:errors.IsCompleted) {
            return
        }
        if ($script:stopped) {
            $status.Text = 'Остановлено оператором.'
        } elseif ($script:worker.ExitCode -ne 0) {
            $status.Text = $script:errors.GetAwaiter().GetResult().Trim()
            $log.AppendText($status.Text + [Environment]::NewLine)
        }
    } catch {
        $status.Text = 'ERR-OOG-004. ' + $_.Exception.Message
        if (-not $script:worker.HasExited) {
            $script:worker.Kill()
        }
    }
    $timer.Stop()
    $script:worker.Dispose()
    $script:worker = $null
    $run.Enabled = $true
    $browse.Enabled = $true
    $stop.Enabled = $false
})

try {
    [void]$form.ShowDialog()
} finally {
    $timer.Dispose()
    if ($script:worker) {
        if (-not $script:worker.HasExited) {
            $script:worker.Kill()
        }
        $script:worker.Dispose()
    }
    $form.Dispose()
}
