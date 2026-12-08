# 弹幕窗口 — 独立进程, 从 danmaku.exe 的结构化事件流 (TCP JSON Lines) 读取。
# 关闭本窗口只关窗口; 采集与托盘继续。由托盘「显示弹幕窗口」拉起。
param([int]$Port = 8796)

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

$mutex = New-Object System.Threading.Mutex($false, 'Local\DanmakuWindow')
if (-not $mutex.WaitOne(0)) { exit 0 }
$script:WinPidFile = Join-Path (Split-Path $PSScriptRoot -Parent) 'logs\window.pid'
try {
  New-Item -ItemType Directory -Force -Path (Split-Path $script:WinPidFile -Parent) | Out-Null
  $pidLine = [string]$PID
  try {
    $pidLine = "$PID|$([System.Diagnostics.Process]::GetCurrentProcess().StartTime.ToUniversalTime().Ticks)"
  } catch {}
  [IO.File]::WriteAllText($script:WinPidFile, $pidLine, (New-Object System.Text.UTF8Encoding($false)))
} catch {}

$script:events = New-Object System.Collections.ArrayList
$script:pendingRows = New-Object System.Collections.ArrayList
$script:paused = $false
$script:client = $null
$script:stream = $null
$script:connectResult = $null
$script:feedPort = $Port
$script:pending = ''
$script:lastTry = [DateTime]::MinValue
$ConnectTimeoutMs = 1500
$RetryIntervalSeconds = 3
$MaxEvents = 200
$MaxLinesPerTick = 500
$Kinds = @('Chat','Gift','EnterRoom','Follow','Like','Subscribe','SuperChat','EndLive','LiveStatus')

$form = New-Object System.Windows.Forms.Form
$form.Text = "弹幕窗口"
$form.Width = 940
$form.Height = 620
$form.StartPosition = 'CenterScreen'
$form.MinimumSize = New-Object System.Drawing.Size(640, 360)

$top = New-Object System.Windows.Forms.FlowLayoutPanel
$top.Dock = 'Top'
$top.Height = 64
$top.WrapContents = $true
$top.AutoScroll = $false

$filters = @{}
foreach ($k in $Kinds) {
  $cb = New-Object System.Windows.Forms.CheckBox
  $cb.Text = $k
  $cb.Checked = $true
  $cb.AutoSize = $true
  $cb.Margin = New-Object System.Windows.Forms.Padding(4, 6, 4, 0)
  $cb.add_CheckedChanged({ Refresh-View })
  $top.Controls.Add($cb) | Out-Null
  $filters[$k] = $cb
}

$lbl = New-Object System.Windows.Forms.Label
$lbl.Text = '搜索:'
$lbl.AutoSize = $true
$lbl.Margin = New-Object System.Windows.Forms.Padding(12, 9, 2, 0)
$top.Controls.Add($lbl) | Out-Null
$txt = New-Object System.Windows.Forms.TextBox
$txt.Width = 160
$txt.Margin = New-Object System.Windows.Forms.Padding(0, 6, 4, 0)
$txt.add_TextChanged({
  $script:searchTimer.Stop()
  $script:searchTimer.Start()
})
$top.Controls.Add($txt) | Out-Null

$btnPause = New-Object System.Windows.Forms.Button
$btnPause.Text = '暂停'
$btnPause.AutoSize = $true
$btnPause.add_Click({
  $script:paused = -not $script:paused
  $btnPause.Text = if ($script:paused) { '继续' } else { '暂停' }
  if (-not $script:paused) { Refresh-View }
})
$top.Controls.Add($btnPause) | Out-Null

$btnClear = New-Object System.Windows.Forms.Button
$btnClear.Text = '清空'
$btnClear.AutoSize = $true
$btnClear.add_Click({ $script:events.Clear(); $script:pendingRows.Clear(); $list.Items.Clear() })
$top.Controls.Add($btnClear) | Out-Null

$btnCopy = New-Object System.Windows.Forms.Button
$btnCopy.Text = '复制选中'
$btnCopy.AutoSize = $true
$btnCopy.add_Click({
  if ($list.SelectedItems.Count -eq 0) { return }
  $lines = foreach ($it in $list.SelectedItems) {
    "{0} [{1}] {2} uid={3}: {4}" -f $it.SubItems[0].Text, $it.SubItems[1].Text, $it.SubItems[2].Text, $it.SubItems[3].Text, $it.SubItems[4].Text
  }
  try { Set-Clipboard -Value ($lines -join "`r`n") } catch {}
})
$top.Controls.Add($btnCopy) | Out-Null

$auto = New-Object System.Windows.Forms.CheckBox
$auto.Text = '自动滚动'
$auto.Checked = $true
$auto.AutoSize = $true
$auto.Margin = New-Object System.Windows.Forms.Padding(8, 8, 4, 0)
$top.Controls.Add($auto) | Out-Null

$status = New-Object System.Windows.Forms.Label
$status.Text = '未连接'
$status.AutoSize = $true
$status.ForeColor = [System.Drawing.Color]::DimGray
$status.Margin = New-Object System.Windows.Forms.Padding(12, 9, 4, 0)
$top.Controls.Add($status) | Out-Null

$list = New-Object System.Windows.Forms.ListView
$list.Dock = 'Fill'
$list.View = 'Details'
$list.FullRowSelect = $true
$list.GridLines = $true
$list.HideSelection = $false
# Reduce repaint flicker (protected Control.DoubleBuffered).
$dbProp = [System.Windows.Forms.Control].GetProperty('DoubleBuffered', [System.Reflection.BindingFlags]'Instance,NonPublic')
if ($dbProp) { $dbProp.SetValue($list, $true) }
$list.Columns.Add('时间', 72) | Out-Null
$list.Columns.Add('平台', 80) | Out-Null
$list.Columns.Add('类型', 90) | Out-Null
$list.Columns.Add('UID', 150) | Out-Null
$list.Columns.Add('内容', 520) | Out-Null

$form.Controls.Add($list) | Out-Null
$form.Controls.Add($top) | Out-Null

$KindColor = @{
  Chat = [System.Drawing.Color]::Black
  Gift = [System.Drawing.Color]::DarkGoldenrod
  EnterRoom = [System.Drawing.Color]::Gray
  Follow = [System.Drawing.Color]::SteelBlue
  Like = [System.Drawing.Color]::MediumSeaGreen
  Subscribe = [System.Drawing.Color]::DarkViolet
  SuperChat = [System.Drawing.Color]::OrangeRed
  EndLive = [System.Drawing.Color]::DimGray
  LiveStatus = [System.Drawing.Color]::Teal
}

function Pass-Filter([string]$kind, [string]$platform, [string]$content, [string]$uid) {
  if ($filters.ContainsKey($kind) -and -not $filters[$kind].Checked) { return $false }
  $q = $txt.Text.Trim()
  if ($q) {
    $hay = "$platform $kind $content $uid"
    if ($hay.IndexOf($q, [StringComparison]::OrdinalIgnoreCase) -lt 0) { return $false }
  }
  return $true
}

function Add-Row($ev) {
  [void]$script:pendingRows.Add($ev)
  # Keep only the newest rows awaiting the next paint (UI thread stays light).
  while ($script:pendingRows.Count -gt $MaxEvents) { $script:pendingRows.RemoveAt(0) }
}

# Apply queued rows once per tick: batch repaint, keep newest first, preserve
# the reader's scroll position unless they are already at the top.
function Flush-Rows {
  if ($script:pendingRows.Count -eq 0) { return }
  $rows = @($script:pendingRows)
  $script:pendingRows.Clear()
  $top = 0
  try { if ($list.TopItem) { $top = $list.TopItem.Index } } catch {}
  $added = 0
  $list.BeginUpdate()
  foreach ($ev in $rows) {
    if (-not (Pass-Filter $ev.kind $ev.platform $ev.content $ev.uid)) { continue }
    $it = New-Object System.Windows.Forms.ListViewItem($ev.time)
    $it.SubItems.Add($ev.platform) | Out-Null
    $it.SubItems.Add($ev.kind) | Out-Null
    $it.SubItems.Add($ev.uid) | Out-Null
    $it.SubItems.Add($ev.content) | Out-Null
    if ($KindColor.ContainsKey($ev.kind)) { $it.ForeColor = $KindColor[$ev.kind] }
    $list.Items.Insert(0, $it) | Out-Null
    $added++
  }
  while ($list.Items.Count -gt $MaxEvents) { $list.Items.RemoveAt($list.Items.Count - 1) }
  $list.EndUpdate()
  if ($added -gt 0) {
    if ($auto.Checked -and $top -le 0) {
      $list.EnsureVisible(0)
    } elseif ($top -gt 0) {
      $target = [Math]::Min($top + $added, $list.Items.Count - 1)
      try { $list.TopItem = $list.Items[$target] } catch { try { $list.EnsureVisible($target) } catch {} }
    }
  }
}

function Refresh-View {
  $script:pendingRows.Clear()
  $list.BeginUpdate()
  $list.Items.Clear()
  $n = $script:events.Count
  $start = [Math]::Max(0, $n - $MaxEvents)
  # Walk newest -> oldest and append, so the newest row ends up at the top.
  for ($i = $n - 1; $i -ge $start; $i--) {
    $ev = $script:events[$i]
    if (-not (Pass-Filter $ev.kind $ev.platform $ev.content $ev.uid)) { continue }
    $it = New-Object System.Windows.Forms.ListViewItem($ev.time)
    $it.SubItems.Add($ev.platform) | Out-Null
    $it.SubItems.Add($ev.kind) | Out-Null
    $it.SubItems.Add($ev.uid) | Out-Null
    $it.SubItems.Add($ev.content) | Out-Null
    if ($KindColor.ContainsKey($ev.kind)) { $it.ForeColor = $KindColor[$ev.kind] }
    $list.Items.Add($it) | Out-Null
  }
  $list.EndUpdate()
  if ($auto.Checked -and $list.Items.Count -gt 0) { $list.EnsureVisible(0) }
}

function Disconnect-Feed([string]$Reason = '未连接，重试中…') {
  $script:lastTry = [DateTime]::Now
  $script:connectResult = $null
  if ($script:client) { try { $script:client.Close() } catch {} }
  $script:client = $null
  $script:stream = $null
  $script:status.Text = $Reason
}

# daemon 在端口回退时把实际端口写入 logs/.event_port；每次重连都要重读，
# 否则 8796→8797 或重启换端口后窗口会一直连旧端口。
function Get-FeedPort {
  $path = Join-Path (Split-Path $PSScriptRoot -Parent) 'logs\.event_port'
  try {
    $raw = [IO.File]::ReadAllText($path).Trim()
    $parsed = 0
    if ([int]::TryParse($raw, [ref]$parsed) -and $parsed -ge 1 -and $parsed -le 65535) {
      return $parsed
    }
  } catch {}
  return $null
}

# 连接必须非阻塞：BeginConnect 只排队，由 120ms 定时器轮询结果。
# 端口被防火墙丢包时，Connect 会卡十几秒并冻结 UI；这里 1.5 秒即放弃。
function Ensure-Feed {
  $filePort = Get-FeedPort
  $feedPort = if ($null -ne $filePort) { [int]$filePort } else { $Port }
  # daemon 换端口时旧连接可能还“看着”Connected；文件给出新端口就主动重连。
  if ($script:client -and $script:client.Connected) {
    if ($null -ne $filePort -and $feedPort -ne $script:feedPort) { Disconnect-Feed }
    return
  }
  if ($script:connectResult) { return }
  $now = [DateTime]::Now
  if (($now - $script:lastTry).TotalSeconds -lt $RetryIntervalSeconds) { return }
  $script:lastTry = $now
  $script:feedPort = $feedPort
  try {
    $c = New-Object System.Net.Sockets.TcpClient
    $script:client = $c
    $script:connectResult = $c.BeginConnect('127.0.0.1', $feedPort, $null, $null)
    $script:status.Text = "正在连接 127.0.0.1:$feedPort…"
  } catch {
    Disconnect-Feed
  }
}

function Poll-Connect {
  if (-not $script:connectResult) { return }
  $c = $script:client
  if (-not $c) { $script:connectResult = $null; return }
  # WaitOne(0) 只查完成状态；绝不在 UI 线程上等待。
  if ($script:connectResult.AsyncWaitHandle.WaitOne(0)) {
    try {
      $c.EndConnect($script:connectResult)
      $script:stream = $c.GetStream()
      $script:connectResult = $null
      $script:status.Text = "已连接 127.0.0.1:$($script:feedPort)"
    } catch {
      Disconnect-Feed
    }
    return
  }
  if (([DateTime]::Now - $script:lastTry).TotalMilliseconds -ge $ConnectTimeoutMs) {
    Disconnect-Feed '未连接（连接超时），重试中…'
  }
}

function Read-Feed {
  if (-not $script:stream) { return }
  # 对端 FIN/RST 不会改 TcpClient.Connected 的缓存值；Poll+Available 才能发现空闲断线。
  try {
    if ($script:client.Client.Poll(0, [System.Net.Sockets.SelectMode]::SelectRead) -and $script:client.Available -eq 0) {
      Disconnect-Feed
      return
    }
  } catch { Disconnect-Feed; return }
  try {
    while ($script:stream.DataAvailable) {
      $buf = New-Object byte[] 8192
      $n = $script:stream.Read($buf, 0, $buf.Length)
      if ($n -le 0) { Disconnect-Feed; return }
      $script:pending += [System.Text.Encoding]::UTF8.GetString($buf, 0, $n)
    }
  } catch { Disconnect-Feed; return }

  # Split once (not Substring per line); if a burst is huge, keep the newest N
  # lines and drop the stale backlog so the UI never blocks on parsing.
  $lines = $script:pending.Split("`n")
  $script:pending = $lines[$lines.Length - 1]
  $total = $lines.Length - 1
  $startLine = [Math]::Max(0, $total - $MaxLinesPerTick)
  for ($li = $startLine; $li -lt $total; $li++) {
    $line = $lines[$li].Trim()
    if (-not $line) { continue }
    try { $j = $line | ConvertFrom-Json } catch { continue }
    if (-not $j.kind) { continue }
    # Gift has two events: settled=false (show immediately) and settled=true
    # (final total for consumers). The window shows the stream, not the total.
    if ($j.kind -eq 'Gift' -and $j.settled -eq $true) { continue }
    $time = [DateTime]::Now.ToString('HH:mm:ss')
    if ($null -ne $j.ts) {
      try {
        $time = [DateTimeOffset]::FromUnixTimeMilliseconds([long]($j.ts * 1000)).LocalDateTime.ToString('HH:mm:ss')
      } catch {}
    }
    $uid = ''
    if ($j.actor -and $j.actor.uid) { $uid = [string]$j.actor.uid }
    elseif ($null -ne $j.uid) { $uid = [string]$j.uid }
    $ev = [pscustomobject]@{
      time = $time
      platform = [string]$j.platform
      kind = [string]$j.kind
      uid = $uid
      content = [string]$j.body
    }
    [void]$script:events.Add($ev)
    while ($script:events.Count -gt $MaxEvents) { $script:events.RemoveAt(0) }
    if (-not $script:paused) { Add-Row $ev }
  }
}

$script:searchTimer = New-Object System.Windows.Forms.Timer
$script:searchTimer.Interval = 250
$script:searchTimer.add_Tick({
  $script:searchTimer.Stop()
  Refresh-View
})

$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 120
$timer.add_Tick({
  Ensure-Feed
  Poll-Connect
  Read-Feed
  Flush-Rows
})
$timer.Start()

$form.add_FormClosing({
  $timer.Stop()
  if ($script:searchTimer) { $script:searchTimer.Stop() }
  Disconnect-Feed
  try { Remove-Item $script:WinPidFile -Force -ErrorAction SilentlyContinue } catch {}
  try { $mutex.ReleaseMutex() } catch {}
})

[void]$form.ShowDialog()
$timer.Stop()
Disconnect-Feed