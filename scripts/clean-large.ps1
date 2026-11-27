<#
.SYNOPSIS
    Limpia los directorios de build grandes del proyecto CLS, preservando los
    ejecutables clx y clxr.

.DESCRIPTION
    Por defecto borra los directorios aislados `target-*` (target-aot,
    target-parity, target-portable, target-toolchain, etc.) y deja intacto el
    `target/` principal. Antes de borrar, copia el clx/clxr más reciente a
    `tools/bin/` para que no se pierdan.

    Sin `-Force` es un dry-run: muestra qué borraría y cuánto espacio liberaría.

.PARAMETER Force
    Ejecuta la limpieza. Sin este flag no se borra ni se copia nada.

.PARAMETER IncludeMainTarget
    También borra el `target/` principal (build normal de Cargo).

.PARAMETER IncludeCaches
    Borra además `~/.cache/cls`, `.cls-cache` y `.cls-types` del proyecto.

.PARAMETER KeepDir
    Directorio donde guardar clx/clxr. Default: <repo>/tools/bin.

.EXAMPLE
    powershell -File scripts\clean-large.ps1
    # dry-run: muestra qué se borraría

.EXAMPLE
    powershell -File scripts\clean-large.ps1 -Force
    # borra los target-* y guarda clx/clxr en tools/bin

.EXAMPLE
    powershell -File scripts\clean-large.ps1 -Force -IncludeMainTarget -IncludeCaches
    # limpieza completa (deja clx/clxr en tools/bin)
#>
[CmdletBinding()]
param(
    [switch]$Force,
    [switch]$IncludeMainTarget,
    [switch]$IncludeCaches,
    [string]$KeepDir = ""
)

$ErrorActionPreference = "Stop"

$Root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
if ([string]::IsNullOrWhiteSpace($KeepDir)) {
    $KeepDir = Join-Path $Root "tools\bin"
}

function Get-DirectorySize([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return 0 }
    $sum = (Get-ChildItem -LiteralPath $Path -Recurse -File -Force -ErrorAction SilentlyContinue |
        Measure-Object -Property Length -Sum).Sum
    if ($null -eq $sum) { return 0 }
    return [int64]$sum
}

function Format-Size([int64]$Bytes) {
    if ($Bytes -ge 1GB) { return "{0:N2} GB" -f ($Bytes / 1GB) }
    if ($Bytes -ge 1MB) { return "{0:N1} MB" -f ($Bytes / 1MB) }
    return "{0:N0} KB" -f ($Bytes / 1KB)
}

$targets = @(Get-ChildItem -LiteralPath $Root -Directory |
    Where-Object {
        $_.Name -like "target*" -and
        ($IncludeMainTarget -or $_.Name -ne "target")
    } |
    Sort-Object Name)

if ($targets.Count -eq 0 -and -not $IncludeCaches) {
    Write-Host "No hay directorios target-* para limpiar en $Root"
    return
}

$totalBytes = 0
Write-Host "CLS clean-large"
Write-Host "  repo: $Root"
Write-Host "  modo: $(if ($Force) { 'BORRAR' } else { 'DRY-RUN (usá -Force para borrar)' })"
Write-Host ""

if ($targets.Count -gt 0) {
    Write-Host "Directorios de build:"
    foreach ($t in $targets) {
        $size = Get-DirectorySize $t.FullName
        $totalBytes += $size
        Write-Host ("  {0,-28} {1,10}" -f $t.Name, (Format-Size $size))
    }
    Write-Host ""
}

$cachePaths = @()
if ($IncludeCaches) {
    $cachePaths += Join-Path $env:USERPROFILE ".cache\cls"
    $cachePaths += Join-Path $Root ".cls-cache"
    $cachePaths += Join-Path $Root ".cls-types"
    $cachePaths = @($cachePaths | Where-Object { Test-Path -LiteralPath $_ })
    if ($cachePaths.Count -gt 0) {
        Write-Host "Cachés:"
        foreach ($c in $cachePaths) {
            $size = Get-DirectorySize $c
            $totalBytes += $size
            Write-Host ("  {0,-60} {1,10}" -f $c, (Format-Size $size))
        }
        Write-Host ""
    }
}

# Copiar clx/clxr antes de borrar. Se busca en target*/debug|release y en target/.
$binNames = @("clx.exe", "clxr.exe", "clx", "clxr")
$saved = @()
$searchDirs = @($targets | ForEach-Object { $_.FullName })
$searchDirs += @(
    (Join-Path $Root "target"),
    (Join-Path $Root "target-parity")
) | Select-Object -Unique

foreach ($name in $binNames) {
    $candidates = @()
    foreach ($dir in $searchDirs) {
        foreach ($profile in @("debug", "release")) {
            $p = Join-Path (Join-Path $dir $profile) $name
            if (Test-Path -LiteralPath $p) {
                $candidates += Get-Item -LiteralPath $p
            }
        }
    }
    $cargoBin = Join-Path $env:USERPROFILE ".cargo\bin\$name"
    if (Test-Path -LiteralPath $cargoBin) {
        $candidates += Get-Item -LiteralPath $cargoBin
    }

    $latest = $candidates | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($latest) {
        $saved += [PSCustomObject]@{
            Name = $name
            Source = $latest.FullName
            Size = $latest.Length
        }
    }
}

if ($saved.Count -gt 0) {
    Write-Host "Ejecutables que se preservan en $KeepDir :"
    foreach ($s in $saved) {
        Write-Host ("  {0,-10} {1,10}  {2}" -f $s.Name, (Format-Size $s.Size), $s.Source)
    }
    Write-Host ""
} else {
    Write-Host "Aviso: no encontré clx/clxr para preservar."
    Write-Host ""
}

Write-Host ("Espacio a liberar: {0}" -f (Format-Size $totalBytes))
Write-Host ""

if (-not $Force) {
    Write-Host "Dry-run: no se borró nada. Repetí con -Force para ejecutar."
    return
}

if ($saved.Count -gt 0) {
    New-Item -ItemType Directory -Force -Path $KeepDir | Out-Null
    foreach ($s in $saved) {
        $dest = Join-Path $KeepDir $s.Name
        Copy-Item -LiteralPath $s.Source -Destination $dest -Force
        Write-Host "Guardado: $dest"
    }
    Write-Host ""
}

foreach ($t in $targets) {
    Write-Host "Borrando $($t.FullName)..."
    Remove-Item -LiteralPath $t.FullName -Recurse -Force
}

foreach ($c in $cachePaths) {
    Write-Host "Borrando $c..."
    Remove-Item -LiteralPath $c -Recurse -Force
}

Write-Host ""
Write-Host "Listo. Espacio liberado: $(Format-Size $totalBytes)"
if ($saved.Count -gt 0) {
    Write-Host "Ejecutables conservados en: $KeepDir"
}
