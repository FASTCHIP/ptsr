//! No shell lookup, profiles, script files or variable command arguments.
#[cfg(test)]
mod tests;

use std::{
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(super) fn exchange(request: String, cancel: Option<super::Cancel>) -> Option<String> {
    if request.len() > super::MAX_TEXT + 1024 {
        return None;
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut child = Command::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
        .current_dir(r"C:\Windows\System32")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", SCRIPT])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let input = child.stdin.take()?;
    let output = child.stdout.take()?;
    // The watchdog must remain live even when a pipe stalls.
    let io = super::worker("ptsr-print-pipes", move || match cancel {
        Some(token) => super::print_transfer(input, output, &request, &token),
        None => super::transfer(input, output, &request),
    });
    while let Some(rx) = &io {
        if Instant::now() >= deadline {
            break;
        }
        match child.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Ok(Some(status)) if status.success() => {
                return rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .ok()?;
            }
            Ok(Some(_)) => return None,
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.try_wait();
    None
}

// UTF-8 header with TAB-separated fields and LF terminator. Only send has
// a UTF-8 body followed by one little-endian u16 grant per PrintPage.
const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
try {
    $utf = [Text.UTF8Encoding]::new($false,$true)
    $stream = [Console]::OpenStandardInput()
    $reader = [IO.BinaryReader]::new($stream)
    $stdout = [Console]::OpenStandardOutput()
    $buf = [byte[]]::new(1024)
    $n = 0
    while (($octet = $reader.ReadByte()) -ne 10) {
        if ($n -ge $buf.Length) { exit 1 }
        $buf[$n] = $octet
        $n++
    }
    $request = $utf.GetString($buf,0,$n)
    $tab = [char]9
    $lf = [char]10
    $parts = $request.Split($tab)
    $op = $parts[0]
    if ($op -ceq 'send') {
        if ($parts.Length -ne 5 -or $parts[4] -cnotmatch '\A[1-9][0-9]{0,4}\z') { exit 1 }
        $count = [int]$parts[4]
        if ($count -gt 32768) { exit 1 }
        $data = $reader.ReadBytes($count)
        if ($data.Length -ne $count) { exit 1 }
        $body = $utf.GetString($data)
        if ([string]::IsNullOrWhiteSpace($body)) { exit 1 }
        $newline = [string]$lf
        $rows = $body.Replace(([string][char]13 + $newline),$newline).Split($lf)
        $lines = $rows.Length
        if ($body.EndsWith($newline)) { $lines-- }
        if ($lines -gt 384) { exit 1 }
        foreach ($row in $rows) {
            if ($row -cnotmatch '\A[ -~\u0410-\u044f\u0401\u0451]{0,72}\z' -or
                $row -match '\A *(?:@PJL|%!|%PDF-|\^XA|\^XZ)') { exit 1 }
        }
    } elseif ($stream.ReadByte() -ne -1) { exit 1 }
    function Reply([string]$message) {
        $bytes = $utf.GetBytes($message)
        if ($bytes.Length -gt 65536) { exit 1 }
        $stdout.Write($bytes,0,$bytes.Length)
        exit 0
    }
    Add-Type -AssemblyName System.Printing
    $server = [System.Printing.LocalPrintServer]::new()
    $types = [System.Printing.EnumeratedPrintQueueTypes[]]@('Local')
    [string[]]$drivers = 'HP LaserJet','HP Universal Printing PCL 6','Microsoft IPP Class Driver'
    function LocalKey($q) {
        try {
            if ($null -eq $q) { return $null }
            $name = $q.Name
            if ([string]::IsNullOrWhiteSpace($name) -or $name.Length -gt 160 -or
                $name -match '[\p{C}\\/,]' -or
                ![string]::Equals($name,$q.FullName,[StringComparison]::Ordinal)) { return $null }
            $queuePort = $q.QueuePort
            $queueDriver = $q.QueueDriver
            if ($null -eq $queuePort -or $null -eq $queueDriver) { return $null }
            $port = $queuePort.Name
            $driver = $queueDriver.Name
            if ([string]::IsNullOrWhiteSpace($port) -or $port -cnotmatch '\AUSB[0-9]{3}\z' -or
                [string]::IsNullOrWhiteSpace($driver) -or [Array]::IndexOf($drivers,$driver) -lt 0) { return $null }
            return ($name,$port,$driver -join $tab)
        } catch { return $null }
    }
    $choices = [System.Collections.Generic.SortedDictionary[string,object]]::new([StringComparer]::Ordinal)
    foreach ($q in $server.GetPrintQueues($types)) {
        $key = LocalKey $q
        if ($null -eq $key) { continue }
        $choices.Add($key,$q)
        if ($choices.Count -gt 128) { exit 1 }
    }
    if ($op -ceq 'list') { Reply ($choices.Keys -join $lf) }
    if ($parts.Length -lt 4) { exit 1 }
    $key = $parts[1..3] -join $tab
    if (!$choices.ContainsKey($key)) { exit 1 }
    $queue = $choices[$key]
    if (!$queue) { exit 1 }
    function VerifyQueue {
        $queue.Refresh()
        $now = LocalKey $queue
        if ($null -eq $now -or ![string]::Equals($now,$key,[StringComparison]::Ordinal)) { exit 1 }
    }
    VerifyQueue
    if ($op -in @('probe','send')) {
        if ($queue.IsOffline -or $queue.IsPaused -or $queue.IsInError) { exit 1 }
        if ($op -ceq 'probe') { Reply ('ready',$key -join $tab) }
    }
    function OwnJob([int]$number,[string]$title) {
        if ($number -le 0 -or $title -cnotmatch '\APTSR-[0-9a-f]{32}\z') { exit 1 }
        VerifyQueue
        $item = $queue.GetJob($number)
        $item.Refresh()
        if ($item.JobIdentifier -ne $number -or ![string]::Equals($item.JobName,$title) -or
            ![string]::Equals($item.HostingPrintQueue.FullName,$queue.FullName)) { exit 1 }
        return $item
    }
    if ($op -ceq 'send') {
        Add-Type -AssemblyName System.Drawing
        $title = 'PTSR-' + [Guid]::NewGuid().ToString('N')
        $doc = [System.Drawing.Printing.PrintDocument]::new()
        $doc.DocumentName = $title
        $doc.PrintController = [System.Drawing.Printing.StandardPrintController]::new()
        $settings = $doc.PrinterSettings
        $settings.PrinterName = $queue.Name
        $settings.PrintToFile = $false
        $settings.Copies = 1
        if (!$settings.IsValid -or ![string]::Equals($settings.PrinterName,$queue.Name)) { exit 1 }
        $font = [System.Drawing.Font]::new('Courier New',[single]9)
        $result = @{ offset = 0; pages = 0; failed = $false }
        $doc.add_PrintPage({
            param($sender,$eventArgs)
            $eventArgs.HasMorePages = $false
            $eventArgs.Cancel = $true
            if ($result.failed -or $result.pages -ge 8 -or $result.offset -ge $count) { return }
            $result.failed = $true
            VerifyQueue
            if ($queue.IsOffline -or $queue.IsPaused -or $queue.IsInError) { return }
            $stdout.WriteByte([byte]($result.pages+1))
            $stdout.Flush()
            try { $length = $reader.ReadUInt16() } catch { return }
            $next = $result.offset + $length
            if ($length -eq 0 -or $next -gt $count) { return }
            $page = $utf.GetString($data,$result.offset,$length)
            $more = $next -lt $count
            if (!$more -and $stream.ReadByte() -ne -1) { return }
            $height = $page.Split($lf).Length
            if ($page.EndsWith($newline)) { $height-- }
            if ($height -gt 48 -or ($more -and ($height -ne 48 -or !$page.EndsWith($newline)))) { return }
            $graphics = $eventArgs.Graphics
            $area = $graphics.VisibleClipBounds
            $size = $graphics.MeasureString($page,$font)
            if ($size.Width+20 -gt $area.Width -or $size.Height+20 -gt $area.Height) {
                return
            }
            $graphics.DrawString($page,$font,[System.Drawing.Brushes]::Black,[single]($area.X+10),[single]($area.Y+10))
            $result.offset = $next
            $result.pages++
            $result.failed = $false
            $eventArgs.HasMorePages = $more
            $eventArgs.Cancel = $false
        })
        VerifyQueue
        try { $doc.Print() } finally { $font.Dispose(); $doc.Dispose() }
        if ($result.failed -or $result.offset -ne $count) { exit 1 }
        $found = @($queue.GetPrintJobInfoCollection() | Where-Object { [string]::Equals($_.JobName,$title) })
        if ($found.Count -ne 1) { exit 1 }
        $job = OwnJob $found[0].JobIdentifier $title
        Reply ('accepted',$key,$count,$job.JobIdentifier,$title -join $tab)
    }
    if ($parts.Length -ne 6 -or $op -cnotin @('status','cancel')) { exit 1 }
    $job = OwnJob $parts[4] $parts[5]
    $address = $key,$job.JobIdentifier,$job.JobName -join $tab
    if ($job.IsDeleted -or $job.IsDeleting) { exit 1 }
    if ($op -ceq 'cancel') {
        if ($job.IsPrinting -or $job.IsPrinted -or $job.IsCompleted) { Reply ('late',$address -join $tab) }
        $job.Cancel()
        $job = OwnJob $parts[4] $parts[5]
        if ($job.IsDeleted -and !$job.IsPrinted -and !$job.IsCompleted) { Reply ('cancelled',$address -join $tab) }
        exit 1
    }
    if ($job.IsInError) { Reply ('failed',$address -join $tab) }
    if ($job.IsCompleted -or $job.IsPrinted) { Reply ('completed',$address -join $tab) }
    Reply ('pending',$address -join $tab)
} catch { exit 1 }
"#;
