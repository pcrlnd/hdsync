# hdsync installer for Windows (Windows PowerShell 5.1 and PowerShell 7).
#
#   irm https://pcro.land/hdsync-install.ps1 | iex
#
# Downloads the latest hdsync release from GitHub (and verifies its SHA-256
# when GitHub lists one) and installs it. ffmpeg, ffprobe and sox are only
# downloaded (with "hdsync --get-tools") when you give -Tools. Run it again to
# update an existing install.
# While it works it shows "Installing hdsync X..." with cycling dots (only on a
# real console; redirected output gets the line once). The output of the tools
# download is only shown when it fails.
#
# Installs into %LOCALAPPDATA%\Programs\hdsync, adds that folder to the user
# PATH (the machine PATH is never touched), creates a Start menu and a desktop shortcut
# and associates .hdsync project files with hdsync (per user, in HKCU\Software\Classes).
# config.toml and the tools already there are never removed.
#
# Options. With "irm | iex" use the environment variables (set them first,
# e.g.  $env:HDSYNC_TOOLS = 1 ); run as a file, use the parameters:
#   -Tools        HDSYNC_TOOLS=1          also download ffmpeg, ffprobe and sox (hdsync --get-tools)
#   -NoPath       HDSYNC_NO_PATH=1        do not change the user PATH
#   -NoShortcut   HDSYNC_NO_SHORTCUT=1    do not create the Start menu and desktop shortcuts
#   -Dir DIR      HDSYNC_INSTALL_DIR=DIR  install into DIR (for testing)
# (-NoTools / HDSYNC_NO_TOOLS=1 are still accepted: skipping the tools is now the default.)
#
# Example:  .\hdsync-install.ps1 -NoPath -NoShortcut -Dir C:\temp\hdsync

param(
    [switch]$Tools,
    [switch]$NoTools,
    [switch]$NoPath,
    [switch]$NoShortcut,
    [string]$Dir
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'   # the progress bar makes downloads very slow in 5.1
try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch { }

$Repo = 'pcrlnd/hdsync'
$Api = "https://api.github.com/repos/$Repo/releases/latest"
$Asset = 'hdsync.exe'
$Download = "https://github.com/$Repo/releases/latest/download/$Asset"

function Test-EnvFlag([string]$Name) {
    $v = [Environment]::GetEnvironmentVariable($Name)
    if (-not $v) { return $false }
    return @('1', 'true', 'yes', 'y', 'on') -contains $v.Trim().ToLowerInvariant()
}

function Format-PathEntry([string]$Entry) {
    # expand %VARS%, trim spaces, quotes and trailing backslashes
    $e = [Environment]::ExpandEnvironmentVariables($Entry.Trim()).Trim('"')
    return $e.TrimEnd('\')
}

# Returns the new PATH string with $InstallDir added, or $null when it is
# already there (case-insensitive, trailing backslashes ignored).
function Get-PathWithDir([string]$CurrentPath, [string]$InstallDir) {
    $want = Format-PathEntry $InstallDir
    $entries = @()
    if ($CurrentPath) { $entries = @($CurrentPath.Split(';') | Where-Object { $_.Trim() -ne '' }) }
    foreach ($e in $entries) {
        if ((Format-PathEntry $e) -ieq $want) { return $null }
    }
    $base = ''
    if ($CurrentPath) { $base = $CurrentPath.TrimEnd(';') }
    if ($base) { return $base + ';' + $InstallDir.TrimEnd('\') }
    return $InstallDir.TrimEnd('\')
}

# Adds $InstallDir to the PATH value stored under the registry key $KeyPath
# (the user environment key). Reads the raw value so %VAR% entries stay
# unexpanded, and keeps REG_EXPAND_SZ. Returns $true when it changed it.
function Add-DirToRegistryPath([string]$KeyPath, [string]$InstallDir) {
    $raw = ''
    $kind = $null
    if (Test-Path -LiteralPath $KeyPath) {
        $key = Get-Item -LiteralPath $KeyPath
        $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        try { $kind = $key.GetValueKind('Path') } catch { $kind = $null }
    } else {
        New-Item -Path $KeyPath -Force | Out-Null
    }
    $new = Get-PathWithDir $raw $InstallDir
    if ($null -eq $new) { return $false }
    $type = 'ExpandString'
    if ($kind -eq [Microsoft.Win32.RegistryValueKind]::String -and $new -notmatch '%') { $type = 'String' }
    Set-ItemProperty -LiteralPath $KeyPath -Name 'Path' -Value $new -Type $type
    return $true
}

# Tells running programs (Explorer) that the environment changed. Each call
# sends WM_SETTINGCHANGE.
function Send-EnvironmentChange {
    [Environment]::SetEnvironmentVariable('HDSYNC_INSTALL_REFRESH', '1', 'User')
    [Environment]::SetEnvironmentVariable('HDSYNC_INSTALL_REFRESH', $null, 'User')
}

function New-HdsyncShortcut([string]$LinkPath, [string]$Target, [string]$WorkDir) {
    $sh = New-Object -ComObject WScript.Shell
    $lnk = $sh.CreateShortcut($LinkPath)
    $lnk.TargetPath = $Target
    $lnk.WorkingDirectory = $WorkDir
    $lnk.Description = 'Sync a dub to the original audio track'
    $lnk.Save()
}

# Associates .hdsync project files with $Exe for the current user (HKCU only, no
# admin). A choice the user made in Explorer (FileExts\.hdsync\UserChoice) is not touched.
function Register-HdsyncFileType([string]$Exe) {
    $classes = 'HKCU:\Software\Classes'
    $set = {
        param([string]$Path, [string]$Value)
        if (-not (Test-Path -LiteralPath $Path)) { New-Item -Path $Path -Force | Out-Null }
        Set-ItemProperty -LiteralPath $Path -Name '(default)' -Value $Value
    }
    & $set "$classes\.hdsync" 'hdsync.project'
    & $set "$classes\hdsync.project" 'hdsync project'
    & $set "$classes\hdsync.project\DefaultIcon" ('"' + $Exe + '",0')
    & $set "$classes\hdsync.project\shell\open\command" ('"' + $Exe + '" "%1"')
}

# Tells Explorer that file associations changed (SHCNE_ASSOCCHANGED).
function Send-AssocChange {
    if (-not ('HdsyncShell' -as [type])) {
        Add-Type -Namespace '' -Name 'HdsyncShell' -MemberDefinition '[System.Runtime.InteropServices.DllImport("shell32.dll")] public static extern void SHChangeNotify(int wEventId, uint uFlags, System.IntPtr dwItem1, System.IntPtr dwItem2);'
    }
    [HdsyncShell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
}

# Used only to load the functions above for testing.
if (Test-EnvFlag 'HDSYNC_TEST_LIB') { return }

# hdsync logo rendered to ANSI, base64 of the UTF-8 bytes; generated, regenerate if
# the logo changes. Printed only with color and only on the ANSI path.
$script:LogoB64 = 'CiAbWzM4OzU7MTk2beKWiOKWiBtbMG0gICAgICAgICAgG1szODs1OzIwOG3ilogbWzM4OzU7MjE0beKWiBtbMG0gICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgIBtbMG0KIBtbMzg7NTsxOTZt4paI4paI4paE4paE4paEG1swbSAgICAbWzM4OzU7MjA4beKWhOKWhOKWhOKWiBtbMzg7NTsyMTRt4paIG1swbSAgIBtbMzg7NTsyMjBt4paE4paE4paE4paEG1szODs1OzIyNm3iloQbWzBtICAbWzM4OzU7MjI2beKWhOKWhBtbMG0gIBtbMzg7NTsxOTBt4paE4paEG1swbSAgG1szODs1OzE1NG3iloTiloQbWzM4OzU7MTE4beKWhOKWhOKWhBtbMG0gICAgG1szODs1OzgybeKWhBtbMzg7NTs0Nm3iloTiloTiloTiloQbWzBtCiAbWzM4OzU7MTk2beKWiOKWiBtbMG0gIBtbMzg7NTsxOTZt4paIG1szODs1OzIwMm3ilogbWzBtICAbWzM4OzU7MjAybeKWiBtbMzg7NTsyMDht4paIG1swbSAgG1szODs1OzIwOG3ilogbWzM4OzU7MjE0beKWiBtbMG0gIBtbMzg7NTsyMTRt4paAG1szODs1OzIyMG3ilojiloTiloTiloQbWzBtICAgG1szODs1OzIyNm3ilojilogbWzBtICAbWzM4OzU7MTkwbeKWiOKWiBtbMG0gIBtbMzg7NTsxNTRt4paI4paIG1swbSAgG1szODs1OzExOG3ilojilogbWzBtICAbWzM4OzU7ODJt4paI4paIG1swbSAgICAbWzBtCiAbWzM4OzU7MTk2beKWiOKWiBtbMG0gIBtbMzg7NTsxOTZt4paIG1szODs1OzIwMm3ilogbWzBtICAbWzM4OzU7MjAybeKWgBtbMzg7NTsyMDht4paI4paE4paE4paIG1szODs1OzIxNG3ilogbWzBtICAbWzM4OzU7MjE0beKWhBtbMzg7NTsyMjBt4paE4paE4paE4paIG1szODs1OzIyNm3iloAbWzBtICAbWzM4OzU7MjI2beKWgOKWiBtbMzg7NTsxOTBt4paE4paE4paI4paIG1swbSAgG1szODs1OzE1NG3ilojilogbWzBtICAbWzM4OzU7MTE4beKWiOKWiBtbMG0gIBtbMzg7NTs4Mm3iloDilogbWzM4OzU7NDZt4paE4paE4paE4paEG1swbQogICAgICAgICAgICAgICAgICAgICAgICAgG1szODs1OzIyNm3iloTiloQbWzM4OzU7MTkwbeKWhOKWhOKWiOKWgBtbMG0gICAgICAgICAgICAgICAgG1swbQoKIBtbMzg7NTsxOTZt4paD4paEG1szODs1OzIyNm3iloHiloQbWzM4OzU7MTk2beKWhxtbMzg7NTsyMjZt4paDG1szODs1OzQ2beKWh+KWgxtbMG0gICAbWzM4OzU7MTk2beKWgeKWg+KWgRtbMzg7NTsyMjZt4paEG1szODs1OzE5Nm3ilogbWzM4OzU7MjI2beKWgxtbMzg7NTs0Nm3ilofiloQbWzBtICAgIBtbMzg7NTsxOTZt4paDG1swbSAbWzM4OzU7MjI2beKWgxtbMzg7NTsxOTZt4paIG1szODs1OzIyNm3iloQbWzM4OzU7NDZt4paH4paFG1swbSAgICAbWzM4OzU7MTk2beKWghtbMG0gG1szODs1OzIyNm3iloIbWzM4OzU7MTk2beKWiOKWhRtbMzg7NTs0Nm3ilofiloYbWzM4OzU7MTk2beKWgRtbMG0gG1szODs1OzQ2beKWgRtbMG0gG1szODs1OzE5Nm3iloEbWzBtCiAbWzM4OzU7MTk2beKWiOKWiBtbMzg7NTsyMjZt4paI4paI4paI4paI4paI4paI4paGG1szODs1OzQ2beKWheKWhxtbMzg7NTsxOTZt4paI4paIG1szODs1OzIyNm3ilojilojilojilojilojilojilocbWzM4OzU7NDZt4paG4paIG1szODs1OzE5Nm3ilojilogbWzM4OzU7MjI2beKWiOKWiOKWiOKWiOKWiOKWiOKWiBtbMzg7NTs0Nm3ilofilogbWzM4OzU7MjI2beKWhxtbMzg7NTsxOTZt4paIG1szODs1OzIyNm3ilojilojilojilojilojilojilogbWzM4OzU7NDZt4paH4paIG1szODs1OzIyNm3iloUbWzM4OzU7MTk2beKWiBtbMG0K'

# ---- colors: same palette as deew (none with NO_COLOR or redirected output) --
# bold cyan = hdsync, bold yellow = paths, yellow = warnings, gray = details,
# white on red = ERROR.
$script:Esc = [string][char]27
$script:UseColor = $false
$script:UseAnsi = $false
try {
    if (-not [Environment]::GetEnvironmentVariable('NO_COLOR') -and -not [Console]::IsOutputRedirected) {
        $script:UseColor = $true
        if ($PSVersionTable.PSVersion.Major -ge 6 -or $Host.UI.SupportsVirtualTerminal) { $script:UseAnsi = $true }
    }
} catch { }

# Segments are @(text, style) pairs; styles: plain, bold-cyan, bold-yellow,
# yellow, gray, error.
function Get-Ansi([string]$Style) {
    $e = $script:Esc
    switch ($Style) {
        'bold-cyan'   { return "$e[1;36m" }
        'yellow'      { return "$e[33m" }
        'bold-yellow' { return "$e[1;33m" }
        'gray'        { return "$e[38;5;240m" }
        'error'       { return "$e[38;5;231;41m" }
        default       { return '' }
    }
}

function Write-Segments($Segments, [switch]$NoNewline) {
    foreach ($seg in $Segments) {
        $text = [string]$seg[0]
        $style = [string]$seg[1]
        if ($text -eq '') { continue }
        if (-not $script:UseColor -or $style -eq 'plain') {
            Write-Host $text -NoNewline
        } elseif ($script:UseAnsi) {
            Write-Host ((Get-Ansi $style) + $text + $script:Esc + '[0m') -NoNewline
        } else {
            switch ($style) {
                'bold-cyan'   { Write-Host $text -NoNewline -ForegroundColor Cyan }
                'yellow'      { Write-Host $text -NoNewline -ForegroundColor Yellow }
                'bold-yellow' { Write-Host $text -NoNewline -ForegroundColor Yellow }
                'gray'        { Write-Host $text -NoNewline -ForegroundColor DarkGray }
                'error'       { Write-Host $text -NoNewline -ForegroundColor White -BackgroundColor DarkRed }
                default       { Write-Host $text -NoNewline }
            }
        }
    }
    if (-not $NoNewline) { Write-Host '' }
}

function Write-Warn([string]$Text) {
    Write-Segments @(@('Warning:', 'yellow'), @(" $Text", 'plain'))
}

# "Installing hdsync X..." line with cycling dots. Animated only on a console
# (rewritten with a carriage return); otherwise printed once.
$script:SpinOpen = $false
$script:SpinTag = ''
$script:SpinN = 3
$script:SpinWatch = $null

function Write-Spin([int]$N) {
    $dots = ('.' * $N).PadRight(3)
    Write-Segments @(@("`r", 'plain'), @('Installing ', 'plain'), @($script:SpinTag, 'bold-cyan'), @($dots, 'plain')) -NoNewline
}

function Start-Spin([string]$Tag) {
    $script:SpinTag = $Tag
    if ($script:UseColor) {
        $script:SpinOpen = $true
        $script:SpinN = 1
        $script:SpinWatch = [Diagnostics.Stopwatch]::StartNew()
        Write-Spin 1
    } else {
        Write-Segments @(@('Installing ', 'plain'), @($Tag, 'bold-cyan'), @('...', 'plain'))
    }
}

# advance the dots when enough time has passed
function Step-Spin {
    if (-not $script:SpinOpen) { return }
    if ($script:SpinWatch.ElapsedMilliseconds -lt 330) { return }
    $script:SpinWatch.Restart()
    $script:SpinN = ($script:SpinN % 3) + 1
    Write-Spin $script:SpinN
}

function Stop-Spin {
    if (-not $script:SpinOpen) { return }
    Write-Spin 3
    Write-Host ''
    $script:SpinOpen = $false
}

# Downloads $Url to $File without blocking the dots.
function Get-FileWithSpin([string]$Url, [string]$File) {
    Add-Type -AssemblyName System.Net.Http
    $client = New-Object System.Net.Http.HttpClient
    try {
        $client.Timeout = [TimeSpan]::FromMinutes(30)
        [void]$client.DefaultRequestHeaders.TryAddWithoutValidation('User-Agent', 'hdsync-installer')
        $task = $client.GetByteArrayAsync($Url)
        try {
            while (-not $task.Wait(100)) { Step-Spin }
            $bytes = $task.Result
        } catch {
            $ex = $_.Exception
            while ($ex.InnerException -and ($ex -is [AggregateException] -or $ex -is [System.Management.Automation.MethodInvocationException])) { $ex = $ex.InnerException }
            throw "Download failed: $Url ($($ex.Message))"
        }
        [IO.File]::WriteAllBytes($File, $bytes)
    } finally {
        $client.Dispose()
    }
}

function Write-Logo {
    if (-not ($script:UseColor -and $script:UseAnsi)) { return }
    try {
        $logo = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($script:LogoB64))
        Write-Host $logo.TrimEnd("`n")
        Write-Host ''
    } catch { }
}

function Invoke-Install {
    Write-Logo

    # ---- options ------------------------------------------------------------
    # tools are opt-in; -NoTools / HDSYNC_NO_TOOLS still win over -Tools / HDSYNC_TOOLS
    $wantTools = $Tools.IsPresent -or (Test-EnvFlag 'HDSYNC_TOOLS')
    $skipTools = (-not $wantTools) -or $NoTools.IsPresent -or (Test-EnvFlag 'HDSYNC_NO_TOOLS')
    $skipPath = $NoPath.IsPresent -or (Test-EnvFlag 'HDSYNC_NO_PATH')
    $skipShortcut = $NoShortcut.IsPresent -or (Test-EnvFlag 'HDSYNC_NO_SHORTCUT')

    $installDir = $Dir
    if (-not $installDir) { $installDir = [Environment]::GetEnvironmentVariable('HDSYNC_INSTALL_DIR') }
    if (-not $installDir) {
        if (-not $env:LOCALAPPDATA) { throw 'LOCALAPPDATA is not set.' }
        $installDir = Join-Path $env:LOCALAPPDATA 'Programs\hdsync'
    }
    $installDir = [IO.Path]::GetFullPath($installDir)

    if (-not [Environment]::Is64BitOperatingSystem) { throw 'hdsync needs a 64-bit Windows.' }

    # warnings are collected and printed after the spinner stops
    $warnings = @()

    # ---- release ------------------------------------------------------------
    $tag = ''
    $want = ''
    try {
        $release = Invoke-RestMethod -Uri $Api -Headers @{ 'User-Agent' = 'hdsync-installer' } -UseBasicParsing
        $tag = [string]$release.tag_name
        $a = @($release.assets | Where-Object { $_.name -eq $Asset })[0]
        if ($a -and ([string]$a.digest) -match '^sha256:([0-9a-fA-F]{64})$') { $want = $Matches[1] }
    } catch {
        $warnings += "Could not read the release info from GitHub ($($_.Exception.Message))."
    }
    if ($tag) { Start-Spin "hdsync $tag" } else { Start-Spin 'hdsync' }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('hdsync-install-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    $dest = Join-Path $installDir $Asset
    try {
        # download and verify first, install afterwards
        $file = Join-Path $tmp $Asset
        Get-FileWithSpin $Download $file
        Step-Spin
        if ($want) {
            $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash
            if ($got -ine $want) { throw "SHA-256 mismatch for $Asset (expected $want, got $got); nothing was installed." }
        } else {
            $warnings += 'No SHA-256 to verify the download with (relying on HTTPS only).'
        }
        Step-Spin

        New-Item -ItemType Directory -Path $installDir -Force | Out-Null
        $part = $dest + '.new'
        try {
            Copy-Item -LiteralPath $file -Destination $part -Force
            try {
                Move-Item -LiteralPath $part -Destination $dest -Force
            } catch {
                # a running program can't be overwritten, but it can be renamed
                if (-not (Test-Path -LiteralPath $dest)) { throw }
                $old = $dest + '.old'
                Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
                Move-Item -LiteralPath $dest -Destination $old -Force
                try {
                    Move-Item -LiteralPath $part -Destination $dest -Force
                } catch {
                    Move-Item -LiteralPath $old -Destination $dest -Force -ErrorAction SilentlyContinue
                    throw
                }
            }
        } catch {
            Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
            throw "Could not write $dest. Is hdsync running? Close it and run the installer again. ($($_.Exception.Message))"
        }
        Remove-Item -LiteralPath ($dest + '.old') -Force -ErrorAction SilentlyContinue
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
    Step-Spin

    # ---- PATH ---------------------------------------------------------------
    $pathSegs = @()
    if ($skipPath) {
        $pathSegs = @(, @('PATH left unchanged.', 'plain'))
    } else {
        if (Add-DirToRegistryPath 'HKCU:\Environment' $installDir) {
            Send-EnvironmentChange
            $pathSegs = @(@('Added ', 'plain'), @($installDir, 'bold-yellow'), @(' to the user PATH. Open a new terminal to use it.', 'plain'))
        } else {
            $pathSegs = @(@($installDir, 'bold-yellow'), @(' is already on the user PATH.', 'plain'))
        }
        $newSession = Get-PathWithDir $env:Path $installDir
        if ($null -ne $newSession) { $env:Path = $newSession }
    }
    Step-Spin

    # ---- Start menu and desktop shortcuts (failures are ignored) -------------
    $shortcuts = @()
    if (-not $skipShortcut) {
        try {
            $programs = [Environment]::GetFolderPath('Programs')
            if ($programs) {
                if (-not (Test-Path -LiteralPath $programs)) { New-Item -ItemType Directory -Path $programs -Force | Out-Null }
                $lnk = Join-Path $programs 'hdsync.lnk'
                New-HdsyncShortcut $lnk $dest $installDir
                $shortcuts += $lnk
            }
        } catch { }
        try {
            $desktopDir = [Environment]::GetFolderPath('Desktop')
            if ($desktopDir -and (Test-Path -LiteralPath $desktopDir)) {
                $lnk = Join-Path $desktopDir 'hdsync.lnk'
                New-HdsyncShortcut $lnk $dest $installDir
                $shortcuts += $lnk
            }
        } catch { }
    }
    Step-Spin

    # ---- .hdsync file association (per user; failures are warnings) -----------
    try {
        Register-HdsyncFileType $dest
    } catch {
        $warnings += "Could not associate .hdsync files with hdsync ($($_.Exception.Message))."
    }
    try {
        Send-AssocChange
    } catch {
        $warnings += "Could not tell Explorer about the .hdsync association ($($_.Exception.Message)); it may need a restart or sign-out to show."
    }
    Step-Spin

    # ---- tools (output is only shown when it fails) --------------------------
    $toolsFailed = $false
    $toolsLines = @()
    if (-not $skipTools) {
        $outFile = [IO.Path]::GetTempFileName()
        $errFile = [IO.Path]::GetTempFileName()
        try {
            $p = Start-Process -FilePath $dest -ArgumentList '--get-tools' -NoNewWindow -PassThru -RedirectStandardOutput $outFile -RedirectStandardError $errFile
            $null = $p.Handle   # keeps the exit code readable in Windows PowerShell 5.1
            while (-not $p.HasExited) { Step-Spin; Start-Sleep -Milliseconds 100 }
            $p.WaitForExit()
            if ($p.ExitCode -ne 0) { $toolsFailed = $true }
        } catch {
            $toolsFailed = $true
            $toolsLines += $_.Exception.Message
        }
        if ($toolsFailed) {
            foreach ($f in @($outFile, $errFile)) {
                try {
                    foreach ($line in @(Get-Content -LiteralPath $f -ErrorAction SilentlyContinue)) {
                        $t = ([string]$line).TrimEnd()
                        if ($t -ne '') { $toolsLines += $t }
                    }
                } catch { }
            }
        }
        Remove-Item -LiteralPath $outFile, $errFile -Force -ErrorAction SilentlyContinue
    }
    Stop-Spin

    # ---- warnings -----------------------------------------------------------
    foreach ($w in $warnings) { Write-Warn $w }
    if ($toolsFailed) {
        Write-Warn 'some tools could not be downloaded; run hdsync --get-tools again later (or use Tools > Tools setup in the app).'
        foreach ($l in $toolsLines) { Write-Segments @(, @("    $l", 'gray')) }
    }

    # ---- summary ------------------------------------------------------------
    Write-Segments @(@('  Installed: ', 'gray'), @($dest, 'bold-yellow'))
    $shortcutLabel = '  Shortcut:  '
    foreach ($lnk in $shortcuts) {
        Write-Segments @(@($shortcutLabel, 'gray'), @($lnk, 'bold-yellow'))
        $shortcutLabel = ' ' * 13
    }
    Write-Segments (@(, @('  PATH:      ', 'gray')) + $pathSegs)
    Write-Host ''
    Write-Host 'Start it from the Start menu or the desktop, or from a terminal: hdsync [original] [second track]'
}

$isFile = [bool]$PSCommandPath
try {
    Invoke-Install
} catch {
    if ($script:SpinOpen) { Write-Host ''; $script:SpinOpen = $false }
    Write-Segments @(@('ERROR:', 'error'), @(" $($_.Exception.Message)", 'plain'))
    # never "exit" under iex: it would close the user's terminal
    if ($isFile) { exit 1 }
}
