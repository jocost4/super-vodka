<#
.SYNOPSIS
Instalador guiado do SuperVodka para Windows x64 (NVIDIA RTX e AMD Radeon).
.DESCRIPTION
Funciona tanto no pacote portatil (com vodka.exe ao lado) quanto em um clone do codigo-fonte
(compila com cargo build --release --bin vodka).
Detecta a GPU (NVIDIA ou AMD) e VRAM real (64-bit), baixa e verifica as DLLs oficiais via
scripts\get-runtimes.ps1 (SHA-256 + assinatura), cria vodka-portable.txt, gera
Jogar-SuperVodka.cmd pronto com as flags otimizadas e opcionalmente cria atalho na Area de Trabalho.
#>
[CmdletBinding()]
param(
    [ValidateSet('auto', 'nvidia', 'amd')]
    [string]$Gpu = 'auto',
    [string]$GameExe = '',
    [ValidateSet('auto', 'series-s', 'series-x')]
    [string]$Profile = 'auto',
    [string]$Resolution = '',
    [ValidateSet('auto', 'off', 'xess', 'dlss', 'fsr')]
    [string]$FrameGen = 'auto',
    [string]$InstallDir = '',
    [switch]$BuildFromSource,
    [switch]$NativeCpu,
    [switch]$SkipRuntimes,
    [switch]$SkipPrepare,
    [switch]$NoShortcut,
    [switch]$NonInteractive,
    [switch]$Help
)

$ErrorActionPreference = 'Stop'

if ($Help) {
    Get-Help $PSCommandPath -Detailed
    return
}

function Write-Banner {
    Write-Host ''
    Write-Host '=========================================================' -ForegroundColor Cyan
    Write-Host '   SuperVodka - Instalador Facil (NVIDIA RTX & AMD)      ' -ForegroundColor Cyan
    Write-Host '   SuperVodka v0.9.4 (base VODKA v0.9.2, GPL-3.0-or-later)' -ForegroundColor DarkCyan
    Write-Host '=========================================================' -ForegroundColor Cyan
    Write-Host ''
}

function Get-DetectedGpu {
    $candidates = @()
    $controllers = @()
    try {
        $controllers = @(Get-CimInstance -ClassName Win32_VideoController -ErrorAction Stop)
    } catch {
        $controllers = @()
    }

    # Ler VRAM 64-bit real do registro para placas com > 4 GB (AdapterRAM trunca em 32-bit).
    $regBase = 'HKLM:\SYSTEM\ControlSet001\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}'
    $regEntries = @()
    try {
        Get-ChildItem -LiteralPath $regBase -ErrorAction SilentlyContinue |
            Where-Object { $_.PSChildName -match '^\d{4}$' } |
            ForEach-Object {
                $props = Get-ItemProperty -LiteralPath $_.PSPath -ErrorAction SilentlyContinue
                if ($null -ne $props) {
                    $desc = [string]$props.DriverDesc
                    $qw = 0L
                    if ($null -ne $props.'HardwareInformation.qwMemorySize') {
                        try { $qw = [Convert]::ToInt64($props.'HardwareInformation.qwMemorySize') } catch { $qw = 0L }
                    }
                    if ($desc -or $qw -gt 0) {
                        $regEntries += [pscustomobject]@{
                            Name   = $desc
                            VramMB = if ($qw -gt 0) { [int][math]::Floor($qw / 1MB) } else { 0 }
                        }
                    }
                }
            }
    } catch {
        $regEntries = @()
    }

    foreach ($c in $controllers) {
        $name = [string]$c.Name
        if (-not $name) { continue }
        if ($name -match 'Microsoft Basic Display|Microsoft Remote Display|Indirect|Virtual') { continue }

        $vendor = 'unknown'
        if ($name -match 'NVIDIA|GeForce|Quadro|RTX\s*\d|GTX\s*\d') {
            $vendor = 'nvidia'
        } elseif ($name -match 'AMD|Radeon|ATI\b') {
            $vendor = 'amd'
        } elseif ($name -match 'Intel') {
            $vendor = 'intel'
        }

        $vramMB = 0
        $match = $regEntries | Where-Object { $_.Name -eq $name -and $_.VramMB -gt 0 } | Select-Object -First 1
        if ($null -ne $match) {
            $vramMB = $match.VramMB
        } elseif ($null -ne $c.AdapterRAM -and [int64]$c.AdapterRAM -gt 0) {
            $vramMB = [int][math]::Floor([int64]$c.AdapterRAM / 1MB)
        }

        $score = 0
        if ($vendor -in @('nvidia', 'amd')) { $score += 100 }
        if ($vramMB -ge 6000) { $score += 50 }
        if ($name -match 'RTX|RX\s*[6789]\d{3}') { $score += 30 }
        $score += [math]::Min(40, [int]($vramMB / 512))

        $candidates += [pscustomobject]@{
            Name   = $name
            Vendor = $vendor
            VramMB = $vramMB
            Score  = $score
        }
    }

    if ($candidates.Count -eq 0) {
        return [pscustomobject]@{ Name = 'Nao detectada'; Vendor = 'unknown'; VramMB = 0; Score = 0 }
    }
    return ($candidates | Sort-Object -Property Score, VramMB -Descending | Select-Object -First 1)
}

function Prompt-GameExe {
    $selected = ''
    try {
        Add-Type -AssemblyName System.Windows.Forms -ErrorAction Stop
        $dialog = New-Object System.Windows.Forms.OpenFileDialog
        $dialog.Title = 'Selecione o executavel do jogo (game_scarlett_master.exe)'
        $dialog.Filter = 'game_scarlett_master.exe|game_scarlett_master.exe|Executaveis (*.exe)|*.exe'
        $dialog.CheckFileExists = $true
        $dialog.Multiselect = $false
        $owner = New-Object System.Windows.Forms.Form
        $owner.TopMost = $true
        $result = $dialog.ShowDialog($owner)
        if ($result -eq [System.Windows.Forms.DialogResult]::OK) {
            $selected = $dialog.FileName
        }
        $owner.Dispose()
        $dialog.Dispose()
    } catch {
        $selected = ''
    }

    if (-not $selected) {
        Write-Host 'Digite o caminho completo para game_scarlett_master.exe (sem aspas ou com aspas):' -ForegroundColor Yellow
        $raw = Read-Host 'Caminho do jogo'
        $selected = $raw.Trim().Trim('"')
    }
    return $selected
}

function Test-PagefileAdvice {
    try {
        $os = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction Stop
        $totalCommitGB = [math]::Round(($os.TotalVirtualMemorySize / 1MB), 1)
        $ramGB = [math]::Round(($os.TotalVisibleMemorySize / 1MB), 1)
        $pfUsage = @(Get-CimInstance -ClassName Win32_PageFileUsage -ErrorAction SilentlyContinue)
        $pfGB = 0
        foreach ($pf in $pfUsage) {
            $pfGB += [math]::Round(($pf.AllocatedBaseSize / 1024.0), 1)
        }
        if ($totalCommitGB -lt 48) {
            Write-Host ''
            Write-Host "[DICA] Memoria virtual total (Commit) atual: $totalCommitGB GB (RAM: $ramGB GB + Pagefile: $pfGB GB)." -ForegroundColor Yellow
            Write-Host '       O SuperVodka reserva ~20 GB virtuais; se aparecer aviso de memoria do sistema,' -ForegroundColor Yellow
            Write-Host '       aumente o arquivo de paginacao (Pagefile) do Windows para 16-32 GB no SSD' -ForegroundColor Yellow
            Write-Host '       (Configuracoes -> Sistema -> Sobre -> Configuracoes avancadas -> Desempenho).' -ForegroundColor Yellow
        }
    } catch {
        # Informativo apenas; nunca falha a instalacao.
    }
}

Write-Banner

$repoRoot = Split-Path -Parent $PSScriptRoot
$hasPackagedExe = Test-Path -LiteralPath (Join-Path $repoRoot 'vodka.exe') -PathType Leaf
$hasCargoToml = Test-Path -LiteralPath (Join-Path $repoRoot 'Cargo.toml') -PathType Leaf
$sourceMode = $BuildFromSource -or ((-not $hasPackagedExe) -and $hasCargoToml)

if (-not $hasPackagedExe -and -not $hasCargoToml) {
    throw "Pasta invalida: '$repoRoot' nao contem vodka.exe nem Cargo.toml."
}

# 1. Definir pasta de destino
if ($sourceMode) {
    if ($InstallDir) {
        $targetDir = $InstallDir
    } else {
        $defaultTarget = Join-Path (Split-Path -Parent $repoRoot) 'SuperVodka-Run'
        if ($NonInteractive) {
            $targetDir = $defaultTarget
        } else {
            Write-Host "Modo codigo-fonte detectado. Pasta de instalacao padrao: $defaultTarget" -ForegroundColor Gray
            $chosen = Read-Host 'Pressione Enter para usar a padrao ou digite outra pasta'
            $targetDir = if ([string]::IsNullOrWhiteSpace($chosen)) { $defaultTarget } else { $chosen.Trim().Trim('"') }
        }
    }
} else {
    $targetDir = if ($InstallDir) { $InstallDir } else { $repoRoot }
}

$targetDir = [IO.Path]::GetFullPath($targetDir)
if (-not (Test-Path -LiteralPath $targetDir)) {
    New-Item -ItemType Directory -Path $targetDir -Force | Out-Null
}

# 2. Compilar se estiver em modo codigo-fonte
if ($sourceMode) {
    Write-Host ''
    Write-Host '[1/5] Compilando SuperVodka a partir do codigo-fonte...' -ForegroundColor Cyan
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw 'Rust (cargo) nao encontrado no PATH. Instale em https://rustup.rs ou baixe o ZIP pronto em Releases.'
    }
    $cpuFlag = if ($NativeCpu) { 'native' } else { 'x86-64-v3' }
    Write-Host "      RUSTFLAGS=-C target-cpu=$cpuFlag" -ForegroundColor Gray
    Push-Location -LiteralPath $repoRoot
    $prevRustFlags = $env:RUSTFLAGS
    try {
        $env:RUSTFLAGS = "-C target-cpu=$cpuFlag"
        & cargo build --release --bin vodka
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build falhou (codigo $LASTEXITCODE)."
        }
    } finally {
        $env:RUSTFLAGS = $prevRustFlags
        Pop-Location
    }

    $builtExe = Join-Path $repoRoot 'target\release\vodka.exe'
    if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
        throw "Binario esperado nao encontrado: $builtExe"
    }
    Copy-Item -LiteralPath $builtExe -Destination (Join-Path $targetDir 'vodka.exe') -Force

    $builtShaders = Join-Path $repoRoot 'target\shader-replace'
    if (Test-Path -LiteralPath $builtShaders) {
        $destShaders = Join-Path $targetDir 'shader-replace'
        New-Item -ItemType Directory -Path $destShaders -Force | Out-Null
        Copy-Item -Path (Join-Path $builtShaders '*') -Destination $destShaders -Recurse -Force
    }

    $destScripts = Join-Path $targetDir 'scripts'
    New-Item -ItemType Directory -Path $destScripts -Force | Out-Null
    foreach ($f in @('get-runtimes.ps1', 'install-supervodka.ps1')) {
        $src = Join-Path $repoRoot "scripts\$f"
        if (Test-Path -LiteralPath $src -PathType Leaf) {
            Copy-Item -LiteralPath $src -Destination (Join-Path $destScripts $f) -Force
        }
    }
    foreach ($f in @('Instalar-SuperVodka.cmd', 'README.md', 'LICENSE')) {
        $src = Join-Path $repoRoot $f
        if (Test-Path -LiteralPath $src -PathType Leaf) {
            Copy-Item -LiteralPath $src -Destination (Join-Path $targetDir $f) -Force
        }
    }
    Write-Host "      Compilacao concluida e copiada para: $targetDir" -ForegroundColor Green
} elseif ($targetDir -ne [IO.Path]::GetFullPath($repoRoot)) {
    Copy-Item -Path (Join-Path $repoRoot '*') -Destination $targetDir -Recurse -Force
}

$vodkaExe = Join-Path $targetDir 'vodka.exe'
if (-not (Test-Path -LiteralPath $vodkaExe -PathType Leaf)) {
    throw "vodka.exe nao encontrado em '$targetDir'."
}

# 3. Detectar GPU e VRAM
$detected = Get-DetectedGpu
$vramLabel = if ($detected.VramMB -gt 0) { "$([math]::Round($detected.VramMB / 1024.0, 1)) GB" } else { 'desconhecida' }
Write-Host "GPU detectada: $($detected.Name) (VRAM: $vramLabel)" -ForegroundColor White

if ($Gpu -eq 'auto') {
    $gpuChoice = if ($detected.Vendor -eq 'amd') { 'amd' } elseif ($detected.Vendor -eq 'nvidia') { 'nvidia' } else { '' }
    if (-not $NonInteractive) {
        $defaultNum = if ($gpuChoice -eq 'amd') { '2' } else { '1' }
        Write-Host ''
        Write-Host 'Escolha a familia da sua placa de video:' -ForegroundColor Cyan
        Write-Host '  [1] NVIDIA RTX (DLSS + XeSS/DLSS FG)'
        Write-Host '  [2] AMD Radeon RX 6000/7000/9000 (FSR / XeSS - experimental)'
        $ans = Read-Host "Opcao [$defaultNum]"
        if ([string]::IsNullOrWhiteSpace($ans)) { $ans = $defaultNum }
        $Gpu = if ($ans.Trim() -eq '2') { 'amd' } else { 'nvidia' }
    } elseif ($gpuChoice) {
        $Gpu = $gpuChoice
    } else {
        $Gpu = 'nvidia'
    }
}

Write-Host "Modo selecionado: $($Gpu.ToUpperInvariant())" -ForegroundColor Green

# 4. Selecionar executavel do jogo
if (-not $GameExe) {
    if ($NonInteractive) {
        throw 'Em modo -NonInteractive, informe -GameExe com o caminho de game_scarlett_master.exe.'
    }
    Write-Host ''
    Write-Host 'Selecione o executavel do jogo (game_scarlett_master.exe)...' -ForegroundColor Cyan
    $GameExe = Prompt-GameExe
}
$GameExe = $GameExe.Trim().Trim('"')
if (-not (Test-Path -LiteralPath $GameExe -PathType Leaf)) {
    throw "Executavel do jogo nao encontrado: '$GameExe'"
}
$GameExe = [IO.Path]::GetFullPath($GameExe)
$gameDir = Split-Path -Parent $GameExe
Write-Host "Jogo: $GameExe" -ForegroundColor Green

# 5. Perfil do console
if ($Profile -eq 'auto') {
    $defaultProfile = if ($detected.VramMB -ge 11500) { 'series-x' } else { 'series-s' }
    if (-not $NonInteractive) {
        $defaultNum = if ($defaultProfile -eq 'series-x') { '2' } else { '1' }
        Write-Host ''
        Write-Host 'Escolha o perfil grafico base:' -ForegroundColor Cyan
        Write-Host '  [1] Series S (recomendado para 8-10 GB VRAM, mais FPS)'
        Write-Host '  [2] Series X (recomendado para 12+ GB VRAM)'
        $ans = Read-Host "Opcao [$defaultNum]"
        if ([string]::IsNullOrWhiteSpace($ans)) { $ans = $defaultNum }
        $Profile = if ($ans.Trim() -eq '2') { 'series-x' } else { 'series-s' }
    } else {
        $Profile = $defaultProfile
    }
}

# 6. Resolucao
if (-not $Resolution) {
    if (-not $NonInteractive) {
        Write-Host ''
        Write-Host 'Escolha a resolucao de saida:' -ForegroundColor Cyan
        Write-Host '  [1] 1920x1080 (Full HD - padrao)'
        Write-Host '  [2] 2560x1440 (QHD)'
        Write-Host '  [3] 3840x2160 (4K)'
        Write-Host '  [4] auto (usar resolucao do monitor / uw-options.ini)'
        $ans = Read-Host 'Opcao [1]'
        switch ($ans.Trim()) {
            '2' { $Resolution = '2560x1440' }
            '3' { $Resolution = '3840x2160' }
            '4' { $Resolution = 'auto' }
            default { $Resolution = '1920x1080' }
        }
    } else {
        $Resolution = '1920x1080'
    }
}

# 7. Frame Generation
if ($FrameGen -eq 'auto') {
    $defaultFg = if ($Gpu -eq 'amd') { 'off' } else { 'xess' }
    if (-not $NonInteractive) {
        $defaultNum = if ($defaultFg -eq 'xess') { '2' } else { '1' }
        Write-Host ''
        Write-Host 'Frame Generation inicial:' -ForegroundColor Cyan
        Write-Host '  [1] Desligado (mais seguro no primeiro boot, recomendado na AMD)'
        Write-Host '  [2] XeSS FG 2x (recomendado na NVIDIA; tambem funciona na AMD)'
        $ans = Read-Host "Opcao [$defaultNum]"
        if ([string]::IsNullOrWhiteSpace($ans)) { $ans = $defaultNum }
        $FrameGen = if ($ans.Trim() -eq '2') { 'xess' } else { 'off' }
    } else {
        $FrameGen = $defaultFg
    }
}

# 8. Baixar e verificar DLLs oficiais
if (-not $SkipRuntimes) {
    $getRuntimes = Join-Path $PSScriptRoot 'get-runtimes.ps1'
    if (-not (Test-Path -LiteralPath $getRuntimes -PathType Leaf)) {
        $getRuntimes = Join-Path $targetDir 'scripts\get-runtimes.ps1'
    }
    if (-not (Test-Path -LiteralPath $getRuntimes -PathType Leaf)) {
        throw 'scripts\get-runtimes.ps1 nao encontrado.'
    }
    $components = if ($Gpu -eq 'amd') {
        @('D3D12', 'FSR', 'XeSS', 'SDL3')
    } else {
        @('D3D12', 'DLSS', 'Streamline', 'MFG', 'XeSS', 'SDL3')
    }
    Write-Host ''
    Write-Host "Baixando e verificando runtimes oficiais ($($components -join ', '))..." -ForegroundColor Cyan
    & $getRuntimes -Destination $targetDir -Components $components
}

# 9. Garantir modo portatil
$portableMarker = Join-Path $targetDir 'vodka-portable.txt'
if (-not (Test-Path -LiteralPath $portableMarker -PathType Leaf)) {
    [IO.File]::WriteAllBytes($portableMarker, [byte[]]@())
}

# 10. Gerar Jogar-SuperVodka.cmd (CRLF, ASCII seguro)
$lines = New-Object System.Collections.Generic.List[string]
$lines.Add('@echo off')
$lines.Add('setlocal')
$lines.Add('set "ROOT=%~dp0"')
$lines.Add('if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"')
$lines.Add('')
$lines.Add('set "LARP_DATA_DIR=%ROOT%\data"')
$lines.Add('set "LARP_CACHE_DIR=%ROOT%\cache"')

if ($Gpu -eq 'nvidia') {
    $lines.Add('set "LARP_DLSS_PATH=%ROOT%\dlss"')
    $lines.Add('set "LARP_STREAMLINE_DIR=%ROOT%\streamline"')
    $lines.Add('set "LARP_MFG_UNLOCKER=%ROOT%\mfg\MFGUnlocker.dll"')
    $lines.Add('set "LARP_XESS_PATH=%ROOT%\xess"')
    if ($detected.VramMB -gt 0 -and $detected.VramMB -le 10240) {
        $lines.Add('set "LARP_RR=0"')
        $lines.Add('rem Em placas NVIDIA de 12+ GB VRAM voce pode trocar LARP_RR para 1.')
    } elseif ($detected.VramMB -eq 0) {
        $lines.Add('set "LARP_RR=0"')
        $lines.Add('rem Em placas NVIDIA de 12+ GB VRAM voce pode trocar LARP_RR para 1.')
    }
} else {
    $lines.Add('set "LARP_FSR_PATH=%ROOT%\fsr"')
    $lines.Add('set "LARP_XESS_PATH=%ROOT%\xess"')
    $lines.Add('rem Se algum driver RX 6000/9000 travar no shader de vidro, descomente abaixo:')
    $lines.Add('rem set "LARP_AMD_GLASS_PREPASS=0"')
}

if ($Resolution -ne 'auto') {
    $lines.Add("set `"LARP_RESOLUTION=$Resolution`"")
}
$lines.Add('set "LARP_FRAME_RATE=60"')
if ($FrameGen -eq 'xess') {
    $lines.Add('set "LARP_XESS_FG=2"')
}

# Flags verificadas do SuperVodka v0.9.4
$lines.Add('set "LARP_QUEUE_COALESCE=1"')
$lines.Add('set "LARP_DISTANCE_BLUR=0.35"')
$lines.Add('set "LARP_ALIAS_SHARE=1"')
$lines.Add('set "LARP_AUDIO_MMCSS=1"')
$lines.Add('set "LARP_DSTORAGE_STORE_ZLIB=1"')
$lines.Add('set "LARP_DSTORAGE_ZLIB_CAP_MB=24576"')
$lines.Add('set "LARP_INFLATE_CACHE_MB=512"')
$lines.Add('set "LARP_LAZY_PIPELINES=1"')
$lines.Add('set "LARP_LAZY_DRAWN_REPLAY=1"')
$lines.Add('set "LARP_PSO_REPLAY_CAP=6000"')
$lines.Add('set "LARP_PSO_EVICT_MAX=4500"')
$lines.Add('set "LARP_PIPELINE_WAIT_MS=5"')
$lines.Add('set "LARP_XMA_CACHE=1"')
$lines.Add('set "LARP_XMA_CACHE_MB=128"')
$lines.Add('set "LARP_XMA_DISK_CACHE_MB=512"')
$lines.Add('set "LARP_OPT_RELEASE_HELD=1"')
$lines.Add('set "LARP_OPT_VIEW_MIRROR=1"')
if ([Environment]::ProcessorCount -le 12) {
    $lines.Add('set "LARP_THIN_THREADS=4"')
    $lines.Add('set "LARP_THIN_BACKGROUND_MAX=2"')
    $lines.Add('set "LARP_THIN_ADAPTIVE_SHED=1"')
}
$lines.Add('set "LARP_CBV_SCRATCH_REUSE=1"')
$lines.Add('set "LARP_ANISO_16=1"')
$lines.Add('set "LARP_IN_WORLD_PIPELINE_WORKERS=2"')
$lines.Add('set "LARP_MEMORY_AHEAD=1"')
$lines.Add('set "LARP_COPY_SLAB_BUDGET=1"')
$lines.Add('set "LARP_ASYNC_CLOSE=1"')
$lines.Add('set "LARP_CARRIERS=1"')
$lines.Add('set "LARP_RESIDENCY_IDLE_LOW=1"')
$lines.Add('set "LARP_COPY_SLAB_BINS=1"')
$lines.Add('set "LARP_RT_SCOPED_BARRIERS=0"')
$lines.Add('set "LARP_DEFER_CLOSE=1"')
$lines.Add('set "LARP_SAFECOPY_COMPACT=1"')
$lines.Add('set "LARP_THIN_SPIN_US=50"')
$lines.Add('set "LARP_SUBRENDER_TARGETED_WAKE=1"')
$lines.Add('set "LARP_SUBRENDER_LATE_PRODUCER=1"')
$lines.Add('set "LARP_STREAM_SPEED_RULE=soft"')
$lines.Add('set "LARP_ADAPTIVE_MIP_LIMITS=1"')
$lines.Add('set "LARP_LOG=info"')
$lines.Add('')
$lines.Add('cd /d "%ROOT%"')
$lines.Add('if exist "%ROOT%\vodka.log" move /y "%ROOT%\vodka.log" "%ROOT%\vodka.prev.log" >nul')
$lines.Add("`"%ROOT%\vodka.exe`" run `"$GameExe`" --execute --console $Profile > `"%ROOT%\vodka.log`" 2>&1")

$launcherPath = Join-Path $targetDir 'Jogar-SuperVodka.cmd'
$crlfContent = ($lines -join "`r`n") + "`r`n"
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[IO.File]::WriteAllText($launcherPath, $crlfContent, $utf8NoBom)

# 11. Atalho opcional na Area de Trabalho
$createShortcut = -not $NoShortcut
if ($createShortcut -and -not $NonInteractive) {
    Write-Host ''
    $ans = Read-Host 'Criar atalho "SuperVodka" na Area de Trabalho? [S/n]'
    if ($ans.Trim() -match '^[nN]') { $createShortcut = $false }
}
if ($createShortcut) {
    try {
        $desktop = [Environment]::GetFolderPath('Desktop')
        if ($desktop -and (Test-Path -LiteralPath $desktop)) {
            $lnkPath = Join-Path $desktop 'SuperVodka.lnk'
            $wsh = New-Object -ComObject WScript.Shell
            $sc = $wsh.CreateShortcut($lnkPath)
            $sc.TargetPath = $launcherPath
            $sc.WorkingDirectory = $targetDir
            $sc.IconLocation = "$vodkaExe,0"
            $sc.Description = 'Abrir GTA 6 via SuperVodka'
            $sc.Save()
            [void][Runtime.InteropServices.Marshal]::ReleaseComObject($sc)
            [void][Runtime.InteropServices.Marshal]::ReleaseComObject($wsh)
            Write-Host "Atalho criado: $lnkPath" -ForegroundColor Green
        }
    } catch {
        Write-Host "[AVISO] Nao foi possivel criar o atalho na Area de Trabalho: $_" -ForegroundColor Yellow
    }
}

# 12. Dica de Pagefile
Test-PagefileAdvice

# 13. Pre-aquecimento opcional de shaders
if (-not $SkipPrepare -and -not $NonInteractive) {
    Write-Host ''
    Write-Host 'Pre-aquecer shaders agora reduz engasgos na primeira entrada no jogo (pode levar alguns minutos).' -ForegroundColor Gray
    $ans = Read-Host 'Deseja rodar prepare-shaders agora (modo balanced)? [s/N]'
    if ($ans.Trim() -match '^[sSyY]') {
        & $vodkaExe prepare-shaders $gameDir --prepare-mode balanced
    }
}

Write-Host ''
Write-Host '=========================================================' -ForegroundColor Green
Write-Host '  SuperVodka instalado e configurado com sucesso!        ' -ForegroundColor Green
Write-Host '=========================================================' -ForegroundColor Green
Write-Host "  Pasta:    $targetDir"
Write-Host "  Launcher: $launcherPath"
Write-Host "  GPU:      $($Gpu.ToUpperInvariant()) | Perfil: $Profile | Res: $Resolution | FG: $FrameGen"
Write-Host ''
if ($Gpu -eq 'amd') {
    Write-Host '  [AMD] No primeiro boot, pressione F10 no jogo e escolha Upscaler = FSR ou XeSS.' -ForegroundColor Cyan
    Write-Host '        Nao copie a pasta cache/ de uma GPU NVIDIA para uma Radeon.' -ForegroundColor Cyan
    Write-Host ''
}
Write-Host '  Para jogar, abra: Jogar-SuperVodka.cmd (ou o atalho na Area de Trabalho).' -ForegroundColor White
Write-Host ''
