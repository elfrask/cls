# run-projects.ps1 - Smoke de proyectos/ejemplos representativos con `clx run`.
#
# Corre entries autonomos (sin argumentos) y valida exit code + un marcador de
# exito en stdout. Los proyectos que necesitan argumentos o no tienen entry
# autonomo se reportan como SKIP con la razon (no son fallos del baseline).
#
# Uso:
#   powershell -File examples\test\aot-parity\run-projects.ps1
#   powershell -File examples\test\aot-parity\run-projects.ps1 -Filter cmx -Json
#
# Requiere el binario aislado:
#   $env:CARGO_TARGET_DIR='target-parity'; cargo build --bin clx
[CmdletBinding()]
param(
    [string]$Filter = "",
    [switch]$Json,
    [ValidateRange(1, 3600)]
    [int]$TimeoutSeconds = 300
)

$ErrorActionPreference = "Continue"

$script:Here = $PSScriptRoot
$script:Repo = (Resolve-Path (Join-Path $script:Here "..\..\..")).Path
$script:Clx = Join-Path $script:Repo "target-parity\debug\clx.exe"

if (-not (Test-Path $script:Clx)) {
    Write-Host "ERROR: no existe $script:Clx"
    Write-Host "Compila el binario aislado con:"
    Write-Host "  `$env:CARGO_TARGET_DIR='target-parity'; cargo build --bin clx"
    exit 2
}

# Proyectos representativos. `Cwd` es relativo a la raiz del repo; `Entry` es
# relativo a Cwd (igual que los run.ps1 de cada proyecto, porque la resolucion
# de paths nativos/FFI depende del CWD y de la forma del entry).
$projects = @(
    [pscustomobject]@{
        Name = "hello"
        Cwd = "examples/test/hello"
        Entry = "src/main.clsx"
        ExtraArgs = @()
        ExpectPattern = "Hello from CLS!"
        Note = "proyecto minimo generado por clx new"
    },
    [pscustomobject]@{
        Name = "cmx-templates"
        Cwd = "examples/cmx-templates"
        Entry = "src/main.clsx"
        ExtraArgs = @("--add-path-module=../../modules")
        ExpectPattern = "OK: 16 paginas renderizadas"
        Note = "CMX + renderer; escribe out/*.html"
    },
    [pscustomobject]@{
        Name = "lang-features"
        Cwd = "."
        Entry = "examples/lang-features/src/main.clsx"
        ExtraArgs = @("--add-path-module=modules")
        ExpectPattern = "MATRIZ COMPLETA: OK"
        Note = "matriz de features + FFI"
    },
    [pscustomobject]@{
        Name = "conformance"
        Cwd = "."
        Entry = "examples/conformance/src/main.clsx"
        ExtraArgs = @("--add-path-module=modules")
        ExpectPattern = "RESULTADO: OK"
        Note = "differential CLS vs oraculo C (FFI)"
    },
    [pscustomobject]@{
        Name = "brainfuck"
        Cwd = "."
        Entry = "examples/brainfuck/src/main.clsx"
        ExtraArgs = @("--add-path-module=modules")
        ExpectPattern = "RESULTADO: OK"
        Note = "CLS puro vs oraculo C + goldens"
    },
    [pscustomobject]@{
        Name = "sqlite-orm"
        Cwd = "."
        Entry = "examples/sqlite-orm/src/main.clsx"
        ExtraArgs = @()
        ExpectPattern = "CHECK integrity=ok"
        Note = "ORM + FFI SQLite (escribe examples/sqlite-orm/out/)"
    },
    [pscustomobject]@{
        Name = "pkgcheck"
        Cwd = "."
        Entry = "examples/pkgcheck/src/main.clsx"
        ExtraArgs = @()
        ExpectPattern = "corrupt="
        Note = "SHA-256 puro (incluye 1e6 bytes; puede tardar)"
    },
    [pscustomobject]@{
        Name = "jit-examples/modules"
        Cwd = "."
        Entry = "examples/test/jit-examples/modules/src/main.clsx"
        ExtraArgs = @()
        ExpectPattern = "cuadrado: 25"
        Note = "imports namespaced/from/include"
    },
    [pscustomobject]@{
        Name = "jit-examples/modules-isolation"
        Cwd = "."
        Entry = "examples/test/jit-examples/modules-isolation/src/main.clsx"
        ExtraArgs = @()
        ExpectPattern = "pkg: 42 pkg"
        Note = "resolucion por export.entry + aislamiento"
    },
    # --- SKIPs deliberados: entries que no son autonomos.
    [pscustomobject]@{
        Name = "clsh"
        Cwd = "."
        Entry = "examples/clsh/src/main.clsx"
        ExtraArgs = @()
        ExpectPattern = ""
        Note = ""
        Skip = "requiere un script .sh como argumento (args[0])"
    },
    [pscustomobject]@{
        Name = "dns"
        Cwd = "."
        Entry = "examples/dns/src/main.clsx"
        ExtraArgs = @()
        ExpectPattern = ""
        Note = ""
        Skip = "requiere modo 'offline <vec.hex>...' o 'live [host] [port]' (args[0])"
    },
    [pscustomobject]@{
        Name = "scheme"
        Cwd = "."
        Entry = "examples/scheme/src/main.clsx"
        ExtraArgs = @()
        ExpectPattern = ""
        Note = ""
        Skip = "requiere un archivo .scm como argumento (args[0])"
    },
    [pscustomobject]@{
        Name = "snake"
        Cwd = "."
        Entry = "examples/snake/src/main.clsx"
        ExtraArgs = @()
        ExpectPattern = ""
        Note = ""
        Skip = "requiere un archivo de replay como argumento (args[0])"
    }
)

function Test-ProjectFilter {
    param([string]$Name)
    if ([string]::IsNullOrWhiteSpace($Filter)) { return $true }
    if ($Filter.Contains("*") -or $Filter.Contains("?")) {
        return ($Name -like $Filter)
    }
    return ($Name.IndexOf($Filter, [System.StringComparison]::OrdinalIgnoreCase) -ge 0)
}

function Read-Utf8Text {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) { return "" }
    try {
        return [System.IO.File]::ReadAllText($Path, [System.Text.Encoding]::UTF8)
    } catch {
        return ""
    }
}

function Get-ShortLine {
    param([string]$Text, [int]$Max = 120)
    if ($null -eq $Text) { return "" }
    $line = ($Text -split "`n" | Where-Object { $_.Trim() -ne "" } | Select-Object -Last 1)
    if ($null -eq $line) { return "(sin salida)" }
    if ($line.Length -gt $Max) { return $line.Substring(0, $Max) + "..." }
    return $line
}

function Get-BestErrorLine {
    param([string]$Text, [int]$Max = 140)
    if ([string]::IsNullOrWhiteSpace($Text)) { return "(stderr vacio)" }
    $ansi = [char]27 + '\[[0-9;]*m'
    $lines = @($Text -split "`n" |
        ForEach-Object { ($_ -replace $ansi, '').Trim() } |
        Where-Object { $_ -ne "" })
    foreach ($line in $lines) {
        if ($line -match '(?i)(Libreria nativa|no encontrada|\[ERROR\]|Error:|error de compilacion|error de sintaxis)') {
            if ($line.Length -gt $Max) { return $line.Substring(0, $Max) + "..." }
            return $line
        }
    }
    if ($lines.Count -eq 0) { return "(stderr vacio)" }
    $last = $lines[$lines.Count - 1]
    if ($last.Length -gt $Max) { return $last.Substring(0, $Max) + "..." }
    return $last
}

function Quote-ProcessArg {
    param([string]$Arg)
    if ($Arg -match '^[^\s"]*$') { return $Arg }
    return '"' + ($Arg -replace '"', '\"') + '"'
}

function Invoke-ClxProject {
    param(
        [string]$Entry,
        [string[]]$ExtraArgs,
        [string]$WorkingDirectory,
        [int]$TimeoutSec
    )

    $argList = @("run", $Entry) + @($ExtraArgs)

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $exitCode = -1
    $timedOut = $false
    $startError = ""
    $stdout = ""
    $stderr = ""

    try {
        $argString = (($argList | ForEach-Object { Quote-ProcessArg ([string]$_) }) -join " ")
        $utf8 = [System.Text.Encoding]::UTF8

        # System.Diagnostics.Process (no Start-Process): en PowerShell 5.1
        # Start-Process con redireccion devuelve ExitCode = null.
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $script:Clx
        $psi.Arguments = $argString
        $psi.WorkingDirectory = $WorkingDirectory
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.StandardOutputEncoding = $utf8
        $psi.StandardErrorEncoding = $utf8

        $p = New-Object System.Diagnostics.Process
        $p.StartInfo = $psi
        [void]$p.Start()
        $outTask = $p.StandardOutput.ReadToEndAsync()
        $errTask = $p.StandardError.ReadToEndAsync()

        $limitMs = [Math]::Max(1, $TimeoutSec) * 1000
        if (-not $p.WaitForExit($limitMs)) {
            $timedOut = $true
            try { $p.Kill() } catch { }
            try { [void]$p.WaitForExit(5000) } catch { }
        } else {
            $p.WaitForExit()
        }

        try { $stdout = $outTask.Result } catch { }
        try { $stderr = $errTask.Result } catch { }
        try { $exitCode = $p.ExitCode } catch { $exitCode = -1 }
        $p.Dispose()
    } catch {
        $startError = "$_"
    }
    $sw.Stop()

    return [pscustomobject]@{
        Stdout     = $stdout
        Stderr     = $stderr
        ExitCode   = $exitCode
        TimedOut   = $timedOut
        StartError = $startError
        DurationMs = [int]$sw.ElapsedMilliseconds
    }
}

$selected = @($projects | Where-Object { Test-ProjectFilter $_.Name })
if ($selected.Count -eq 0) {
    Write-Host "AVISO: -Filter '$Filter' no selecciono ningun proyecto."
    exit 0
}

Write-Host "== Proyectos/examples (smoke con clx run) =="
Write-Host "CLX: $script:Clx"
Write-Host ("{0,-34} {1,-6} {2,-5} {3,-7} {4}" -f "PROYECTO", "RES", "EXIT", "MS", "DETALLE")
Write-Host ("{0,-34} {1,-6} {2,-5} {3,-7} {4}" -f ("-" * 34), "------", "-----", "-------", "-------")

$results = @()
$pass = 0
$fail = 0
$skip = 0
$totalFail = 0

foreach ($proj in $selected) {
    $status = ""
    $reason = ""
    $detail = ""
    $exitCode = $null
    $durationMs = 0
    $stdout = ""
    $stderr = ""

    if ($null -ne $proj.PSObject.Properties["Skip"] -and -not [string]::IsNullOrWhiteSpace([string]$proj.Skip)) {
        $status = "SKIP"
        $reason = [string]$proj.Skip
        $detail = $reason
    } else {
        $cwdPath = if ($proj.Cwd -eq ".") { $script:Repo } else { Join-Path $script:Repo $proj.Cwd }
        $entryPath = Join-Path $cwdPath $proj.Entry
        if (-not (Test-Path -LiteralPath $entryPath)) {
            $status = "SKIP"
            $reason = "no tiene entry/main ($($proj.Entry))"
            $detail = $reason
        } elseif ((Read-Utf8Text $entryPath) -notmatch '(?m)^\s*(export\s+|public\s+)*function\s+main\s*\(') {
            $status = "SKIP"
            $reason = "no tiene function main ($($proj.Entry))"
            $detail = $reason
        } else {
            $run = Invoke-ClxProject -Entry $proj.Entry -ExtraArgs @($proj.ExtraArgs) `
                -WorkingDirectory $cwdPath -TimeoutSec $TimeoutSeconds
            $stdout = $run.Stdout
            $stderr = $run.Stderr
            $exitCode = $run.ExitCode
            $durationMs = $run.DurationMs

            if ($run.StartError -ne "") {
                $status = "FAIL"
                $reason = "no se pudo iniciar clx: $($run.StartError)"
                $detail = $reason
            } elseif ($run.TimedOut) {
                $status = "FAIL"
                $reason = "timeout despues de ${TimeoutSeconds}s"
                $detail = $reason
            } elseif ($run.ExitCode -ne 0) {
                $status = "FAIL"
                $reason = "exit=$($run.ExitCode)"
                $errLine = Get-BestErrorLine $run.Stderr
                if ($errLine -eq "(stderr vacio)") {
                    $errLine = Get-ShortLine $run.Stdout
                }
                $detail = "$reason ; $errLine"
            } elseif (-not [string]::IsNullOrWhiteSpace([string]$proj.ExpectPattern) -and
                      $run.Stdout -notmatch [string]$proj.ExpectPattern) {
                $status = "FAIL"
                $reason = "no se encontro el patron '$($proj.ExpectPattern)' en stdout"
                $detail = $reason + " ; ultima linea: " + (Get-ShortLine $run.Stdout)
            } else {
                $status = "PASS"
                if (-not [string]::IsNullOrWhiteSpace([string]$proj.ExpectPattern)) {
                    $detail = "patron OK: $($proj.ExpectPattern)"
                } else {
                    $detail = Get-ShortLine $run.Stdout
                }
            }
        }
    }

    switch ($status) {
        "PASS" { $pass++ }
        "FAIL" { $fail++; $totalFail++ }
        "SKIP" { $skip++ }
    }

    $exitDisplay = if ($null -eq $exitCode) { "-" } else { [string]$exitCode }
    $msDisplay = if ($durationMs -gt 0) { [string]$durationMs } else { "-" }
    Write-Host ("{0,-34} {1,-6} {2,-5} {3,-7} {4}" -f $proj.Name, $status, $exitDisplay, $msDisplay, $detail)

    $results += [pscustomobject]@{
        project     = $proj.Name
        cwd         = $proj.Cwd
        entry       = $proj.Entry
        status      = $status
        exit_code   = $exitCode
        duration_ms = $durationMs
        expected    = $proj.ExpectPattern
        actual      = $stdout
        stderr      = $stderr
        reason      = $reason
        note        = $proj.Note
    }
}

Write-Host ""
Write-Host ("Resumen: {0} PASS, {1} FAIL, {2} SKIP ({3} proyectos)" -f $pass, $fail, $skip, $selected.Count)

if ($Json) {
    $jsonPath = Join-Path $script:Here "projects-results.json"
    $jsonText = ConvertTo-Json -InputObject @($results) -Depth 5
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($jsonPath, $jsonText + "`n", $utf8NoBom)
    Write-Host "JSON: $jsonPath"
}

if ($totalFail -gt 0) {
    exit 1
}
exit 0
