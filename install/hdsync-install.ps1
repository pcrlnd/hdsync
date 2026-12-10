# hdsync installer for Windows (Windows PowerShell 5.1 and PowerShell 7).
#
#   irm https://pcro.land/hdsync-install.ps1 | iex
#
# Downloads the latest hdsync release from GitHub (and verifies its SHA-256
# when GitHub lists one), installs it, then runs "hdsync --get-tools" to
# download ffmpeg, ffprobe and sox. Run it again to update an existing install.
#
# Installs into %LOCALAPPDATA%\Programs\hdsync, adds that folder to the user
# PATH (the machine PATH is never touched) and creates a Start menu shortcut.
# config.toml and the tools already there are never removed.
#
# Options. With "irm | iex" use the environment variables (set them first,
# e.g.  $env:HDSYNC_NO_TOOLS = 1 ); run as a file, use the parameters:
#   -NoTools      HDSYNC_NO_TOOLS=1       do not download ffmpeg, ffprobe and sox
#   -NoPath       HDSYNC_NO_PATH=1        do not change the user PATH
#   -NoShortcut   HDSYNC_NO_SHORTCUT=1    do not create the Start menu shortcut
#   -Dir DIR      HDSYNC_INSTALL_DIR=DIR  install into DIR (for testing)
#
# Example:  .\hdsync-install.ps1 -NoPath -NoShortcut -Dir C:\temp\hdsync

param(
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
    $lnk.Description = 'Compare the pitch and speed of two audio tracks'
    $lnk.Save()
}

# Used only to load the functions above for testing.
if (Test-EnvFlag 'HDSYNC_TEST_LIB') { return }

# ---- output: none of the colors with NO_COLOR or redirected output ----------
$script:UseColor = $false
try {
    if (-not [Environment]::GetEnvironmentVariable('NO_COLOR') -and -not [Console]::IsOutputRedirected) { $script:UseColor = $true }
} catch { }

function Write-Color([string]$Text, [string]$Color, [switch]$NoNewline) {
    if ($script:UseColor) { Write-Host $Text -ForegroundColor $Color -NoNewline:$NoNewline } else { Write-Host $Text -NoNewline:$NoNewline }
}

function Write-Step([string]$Text) {
    Write-Color '==>' 'DarkGray' -NoNewline
    Write-Host " $Text"
}

function Write-Warn([string]$Text) {
    Write-Color 'Warning:' 'Yellow' -NoNewline
    Write-Host " $Text"
}

function Write-Detail([string]$Label, [string]$Value) {
    Write-Color "  $Label" 'DarkGray' -NoNewline
    Write-Color $Value 'Yellow'
}

function Invoke-Install {
    # ---- options ------------------------------------------------------------
    $skipTools = $NoTools.IsPresent -or (Test-EnvFlag 'HDSYNC_NO_TOOLS')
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

    # ---- release ------------------------------------------------------------
    Write-Step 'Looking up the latest release'
    $tag = ''
    $want = ''
    try {
        $release = Invoke-RestMethod -Uri $Api -Headers @{ 'User-Agent' = 'hdsync-installer' } -UseBasicParsing
        $tag = [string]$release.tag_name
        $a = @($release.assets | Where-Object { $_.name -eq $Asset })[0]
        if ($a -and ([string]$a.digest) -match '^sha256:([0-9a-fA-F]{64})$') { $want = $Matches[1] }
    } catch {
        Write-Warn "Could not read the release info from GitHub ($($_.Exception.Message))."
    }
    if ($tag) {
        Write-Color 'Installing ' 'Gray' -NoNewline
        Write-Color "hdsync $tag" 'Cyan'
    } else {
        Write-Host 'Installing the latest hdsync'
    }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ('hdsync-install-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    $dest = Join-Path $installDir $Asset
    try {
        # download and verify first, install afterwards
        Write-Color '==>' 'DarkGray' -NoNewline
        Write-Host ' Downloading ' -NoNewline
        Write-Color $Asset 'Yellow' -NoNewline
        $file = Join-Path $tmp $Asset
        try {
            Invoke-WebRequest -Uri $Download -OutFile $file -UseBasicParsing -Headers @{ 'User-Agent' = 'hdsync-installer' }
        } catch { Write-Host ''; throw }
        if ($want) {
            $got = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash
            if ($got -ine $want) { Write-Host ''; throw "SHA-256 mismatch for $Asset (expected $want, got $got); nothing was installed." }
            Write-Host ' (' -NoNewline
            Write-Color 'SHA-256 verified' 'Green' -NoNewline
            Write-Host ')'
        } else {
            Write-Host ''
            Write-Warn 'No SHA-256 to verify the download with (relying on HTTPS only).'
        }

        Write-Step "Installing into $installDir"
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

    # ---- PATH ---------------------------------------------------------------
    $pathNote = ''
    if ($skipPath) {
        $pathNote = 'PATH left unchanged.'
    } else {
        if (Add-DirToRegistryPath 'HKCU:\Environment' $installDir) {
            Send-EnvironmentChange
            $pathNote = "Added $installDir to the user PATH. Open a new terminal to use it."
        } else {
            $pathNote = "$installDir is already on the user PATH."
        }
        $newSession = Get-PathWithDir $env:Path $installDir
        if ($null -ne $newSession) { $env:Path = $newSession }
    }

    # ---- Start menu shortcut ------------------------------------------------
    $shortcutNote = ''
    if (-not $skipShortcut) {
        try {
            $programs = Join-Path ([Environment]::GetFolderPath('Programs')) 'hdsync.lnk'
            New-HdsyncShortcut $programs $dest $installDir
            $shortcutNote = $programs
        } catch {
            Write-Warn "Could not create the Start menu shortcut: $($_.Exception.Message)"
        }
    }

    # ---- tools --------------------------------------------------------------
    $toolsOk = $true
    if (-not $skipTools) {
        Write-Step 'Downloading ffmpeg, ffprobe and sox (hdsync --get-tools)'
        try {
            & $dest --get-tools
            if ($LASTEXITCODE -ne 0) { $toolsOk = $false }
        } catch { $toolsOk = $false }
        if (-not $toolsOk) { Write-Warn 'Some tools could not be downloaded; run "hdsync --get-tools" again later (or use Download tools in the app).' }
    }

    # ---- summary ------------------------------------------------------------
    Write-Host ''
    if ($tag) { Write-Color "hdsync $tag installed." 'Green' } else { Write-Color 'hdsync installed.' 'Green' }
    Write-Detail 'Installed: ' $dest
    Write-Detail 'PATH:      ' $pathNote
    if ($shortcutNote) { Write-Detail 'Shortcut:  ' $shortcutNote }
    Write-Host ''
    Write-Host 'Start it from the Start menu, or from a terminal: hdsync [original] [second track]'
    Write-Host 'Update: run the install command again. Tools: hdsync --get-tools'
}

$isFile = [bool]$PSCommandPath
try {
    Invoke-Install
} catch {
    Write-Color 'ERROR:' 'Red' -NoNewline
    Write-Host " $($_.Exception.Message)"
    # never "exit" under iex: it would close the user's terminal
    if ($isFile) { exit 1 }
}
