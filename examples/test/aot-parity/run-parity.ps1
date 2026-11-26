# run-parity.ps1 - Arnes de paridad de backends CLS.
#
# Compara la salida de `clx run` contra el oraculo .expect de la suite JIT
# (units/ y availible/). El backend `wasm` es el JIT actual (CLS -> WASM ->
# wasmtime). El backend `aot` queda cableado para cuando exista: si `clx run`
# no expone un backend AOT, todos los casos se marcan SKIP y el baseline NO
# falla.
#
# Uso:
#   powershell -File examples\test\aot-parity\run-parity.ps1
#   powershell -File examples\test\aot-parity\run-parity.ps1 -Backend both -Json
#   powershell -File examples\test\aot-parity\run-parity.ps1 -Unit -Filter a1
#
# Requiere: examples/test/aot-parity/cases.json y el binario aislado
#   $env:CARGO_TARGET_DIR='target-parity'; cargo build --bin clx
#
# Politica (replica run-tests.ps1 / run-availible.ps1):
#   - stdout se compara contra .expect normalizando CRLF -> LF en ambos lados.
#   - expectedErrors: exit != 0 y stderr no vacio.
#   - regex: la salida debe matchear el patron (tests no deterministas).
#   - args: se pasan despues de `--`.
#   - skip: metadata de cases.json.
#   - b7 (red): si falla la regex y stderr parece error de red, SKIP.
#
# Salida: PASS/FAIL/SKIP por caso + resumen. Exit 0 si no hay FAIL.
# -Json escribe results.json (array de {case, backend, status, expected,
# actual, stderr, duration_ms, exit_code, reason}).
[CmdletBinding()]
param(
    [ValidateSet("wasm", "aot", "both")]
    [string]$Backend = "wasm",

    [string]$Filter = "",

    # Solo corre units/ (por defecto: units/ + availible/).
    [switch]$Unit,

    [switch]$Json,

    [ValidateRange(1, 3600)]
    [int]$TimeoutSeconds = 60
)

$ErrorActionPreference = "Continue"

$script:Here = $PSScriptRoot
$script:Repo = (Resolve-Path (Join-Path $script:Here "..\..\..")).Path
$script:Clx = Join-Path $script:Repo "target-parity\debug\clx.exe"
$script:JitTest = Join-Path $script:Repo "examples\test\jit-test"
$script:Metadata = @{}

# Estado del probe AOT. Se inicializa solo si -Backend incluye aot.
$script:AotProbed = $false
$script:AotSupported = $false
$script:AotArgs = @()
$script:AotReason = "AOT no implementado"

if (-not (Test-Path $script:Clx)) {
    Write-Host "ERROR: no existe $script:Clx"
    Write-Host "Compila el binario aislado con:"
    Write-Host "  `$env:CARGO_TARGET_DIR='target-parity'; cargo build --bin clx"
    exit 2
}

# ---------------------------------------------------------------------------
# Metadata especial (expectedErrors, args, regex, skip...)
# ---------------------------------------------------------------------------
$metaPath = Join-Path $script:Here "cases.json"
if (-not (Test-Path $metaPath)) {
    Write-Host "ERROR: no existe $metaPath"
    exit 2
}
try {
    $metaRaw = [System.IO.File]::ReadAllText($metaPath, [System.Text.Encoding]::UTF8)
    $metaObj = $metaRaw | ConvertFrom-Json
    foreach ($prop in $metaObj.cases.PSObject.Properties) {
        $script:Metadata[$prop.Name] = $prop.Value
    }
} catch {
    Write-Host "ERROR: cases.json invalido: $_"
    exit 2
}

function Get-CaseMetadata {
    param([string]$CaseId)
    if ($script:Metadata.ContainsKey($CaseId)) {
        return $script:Metadata[$CaseId]
    }
    return $null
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

# Unica normalizacion: CRLF -> LF (Windows vs oraculos generados con LF).
function ConvertTo-NormalizedText {
    param([string]$Text)
    if ($null -eq $Text) { return "" }
    return $Text.Replace("`r`n", "`n")
}

function Get-ShortLine {
    param([string]$Text, [int]$Max = 120)
    if ($null -eq $Text) { return "" }
    $line = ($Text -split "`n" | Where-Object { $_.Trim() -ne "" } | Select-Object -First 1)
    if ($null -eq $line) { return "(sin salida)" }
    if ($line.Length -gt $Max) { return $line.Substring(0, $Max) + "..." }
    return $line
}

function Get-FirstDiffDetail {
    param([string]$Expected, [string]$Actual)
    $e = @($Expected -split "`n")
    $a = @($Actual -split "`n")
    $max = [Math]::Max($e.Count, $a.Count)
    for ($i = 0; $i -lt $max; $i++) {
        $le = if ($i -lt $e.Count) { $e[$i] } else { "<sin linea>" }
        $la = if ($i -lt $a.Count) { $a[$i] } else { "<sin linea>" }
        if ($le -cne $la) {
            if ($le.Length -gt 100) { $le = $le.Substring(0, 100) + "..." }
            if ($la.Length -gt 100) { $la = $la.Substring(0, 100) + "..." }
            return "linea $($i + 1): esperado '$le' / actual '$la'"
        }
    }
    return "misma salida normalizada (diferencia no visible)"
}

# Une un argumento con comillas si tiene espacios. Se pasa un solo string a
# Start-Process para que .NET no reinterprete la lista.
function Quote-ProcessArg {
    param([string]$Arg)
    if ($Arg -match '^[^\s"]*$') { return $Arg }
    return '"' + ($Arg -replace '"', '\"') + '"'
}

function Invoke-ClxProcess {
    param(
        [string]$FilePath,
        [string[]]$AppArgs,
        [string[]]$BackendArgs,
        [string]$WorkingDirectory,
        [int]$TimeoutSec
    )

    $argList = @("run", $FilePath) + @($BackendArgs)
    if ($null -ne $AppArgs -and $AppArgs.Count -gt 0) {
        $argList += "--"
        $argList += $AppArgs
    }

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

# Probe de AOT: si el CLI expone --aot o --backend, se puede comparar contra
# AOT. Hoy no existe, asi que el probe deja AotSupported=$false.
function Initialize-AotProbe {
    if ($script:AotProbed) { return }
    $script:AotProbed = $true

    $help = ""
    try {
        $help = (& $script:Clx run --help 2>&1 | Out-String)
    } catch {
        $help = ""
    }

    if ($help -match '(?im)(^|[\s,])--aot([\s,=]|$)') {
        $script:AotSupported = $true
        $script:AotArgs = @("--aot")
        $script:AotReason = "AOT via --aot"
        return
    }
    if ($help -match '(?im)(^|[\s,])--backend([\s,=]|$)') {
        $script:AotSupported = $true
        $script:AotArgs = @("--backend", "aot")
        $script:AotReason = "AOT via --backend aot"
        return
    }

    $script:AotSupported = $false
    $script:AotArgs = @()
    $script:AotReason = "AOT no implementado (clx run no expone --aot/--backend)"
}

function Test-CaseFilter {
    param([string]$CaseId)
    if ([string]::IsNullOrWhiteSpace($Filter)) { return $true }
    if ($Filter.Contains("*") -or $Filter.Contains("?")) {
        return ($CaseId -like $Filter)
    }
    return ($CaseId.IndexOf($Filter, [System.StringComparison]::OrdinalIgnoreCase) -ge 0)
}

# ---------------------------------------------------------------------------
# Descubrimiento de casos
# ---------------------------------------------------------------------------
$suites = @("units")
if (-not $Unit) { $suites += "availible" }

$cases = @()
foreach ($suite in $suites) {
    $dir = Join-Path $script:JitTest $suite
    if (-not (Test-Path $dir)) {
        Write-Host "AVISO: no existe la suite $dir"
        continue
    }
    $files = Get-ChildItem -LiteralPath $dir -File -Filter *.clsx | Sort-Object Name
    foreach ($f in $files) {
        $caseId = "$suite/$($f.Name)"
        if (-not (Test-CaseFilter $caseId)) { continue }
        $cases += [pscustomobject]@{
            Id     = $caseId
            Suite  = $suite
            Name   = $f.Name
            Path   = $f.FullName
            Expect = [System.IO.Path]::ChangeExtension($f.FullName, ".expect")
        }
    }
}

Write-Host "== Paridad de backends CLS =="
Write-Host "CLX: $script:Clx"
Write-Host "Casos seleccionados: $($cases.Count)"
Write-Host ""

$results = @()
$totalFail = 0

# Backends efectivos: wasm | aot | both.
$backendList = @()
switch ($Backend.ToLowerInvariant()) {
    "wasm" { $backendList = @("wasm") }
    "aot"  { $backendList = @("aot") }
    "both" { $backendList = @("wasm", "aot") }
}

foreach ($be in $backendList) {
    if ($be -eq "aot") { Initialize-AotProbe }

    $pass = 0
    $fail = 0
    $skip = 0
    $aotUnsupported = ($be -eq "aot" -and -not $script:AotSupported)

    Write-Host "== Backend $be =="
    if ($be -eq "aot") {
        if ($script:AotSupported) {
            Write-Host "AOT: disponible ($script:AotReason)"
        } else {
            Write-Host "AOT: SKIP - $script:AotReason"
        }
    }
    Write-Host ("{0,-40} {1,-6} {2,-5} {3}" -f "CASO", "RES", "EXIT", "DETALLE")
    Write-Host ("{0,-40} {1,-6} {2,-5} {3}" -f ("-" * 40), "------", "-----", "-------")

    foreach ($c in $cases) {
        $meta = Get-CaseMetadata $c.Id
        $expectedText = ""
        $actualText = ""
        $stderrText = ""
        $exitCode = $null
        $durationMs = 0
        $status = ""
        $reason = ""
        $detail = ""

        # --- AOT no implementado: SKIP explicito, sin ejecutar nada.
        if ($aotUnsupported) {
            if (Test-Path $c.Expect) {
                $expectedText = ConvertTo-NormalizedText (Read-Utf8Text $c.Expect)
            }
            $status = "SKIP"
            $reason = $script:AotReason
            $detail = $reason
        }
        # --- Skip declarado en metadata (ej. libmod sin main).
        elseif ($null -ne $meta -and $null -ne $meta.skip) {
            if (Test-Path $c.Expect) {
                $expectedText = ConvertTo-NormalizedText (Read-Utf8Text $c.Expect)
            }
            $status = "SKIP"
            $reason = [string]$meta.skip
            $detail = $reason
        }
        else {
            $appArgs = @()
            if ($null -ne $meta -and $null -ne $meta.args) {
                $appArgs = @($meta.args | ForEach-Object { [string]$_ })
            }
            $backendArgs = @()
            if ($be -eq "aot") { $backendArgs = $script:AotArgs }

            $run = Invoke-ClxProcess -FilePath $c.Path -AppArgs $appArgs `
                -BackendArgs $backendArgs -WorkingDirectory $script:Repo `
                -TimeoutSec $TimeoutSeconds

            $stdoutNorm = ConvertTo-NormalizedText $run.Stdout
            $stderrText = $run.Stderr
            $exitCode = $run.ExitCode
            $durationMs = $run.DurationMs

            if ($run.StartError -ne "") {
                $status = "FAIL"
                $reason = "no se pudo iniciar clx: $($run.StartError)"
                $actualText = $stdoutNorm
                $detail = $reason
            }
            elseif ($run.TimedOut) {
                $status = "FAIL"
                $reason = "timeout despues de ${TimeoutSeconds}s"
                $actualText = $stdoutNorm
                $detail = $reason
            }
            # --- expectedErrors: exit != 0 y stderr no vacio.
            elseif ($null -ne $meta -and $meta.expectedErrors -eq $true) {
                $expectedText = "exit != 0 + stderr no vacio"
                if ($run.ExitCode -ne 0 -and -not [string]::IsNullOrWhiteSpace($run.Stderr)) {
                    $status = "PASS"
                    $actualText = "exit=$($run.ExitCode); stderr=$((Get-ShortLine $run.Stderr))"
                    $detail = Get-ShortLine $run.Stderr
                } else {
                    $status = "FAIL"
                    $reason = "se esperaba error (exit != 0 + stderr), salio exit=$($run.ExitCode) y stderr vacio=$([string]::IsNullOrWhiteSpace($run.Stderr))"
                    $actualText = "exit=$($run.ExitCode); stderr=$($run.Stderr)"
                    $detail = $reason
                }
            }
            # --- regex: salida no determinista (bench_fib, b7).
            elseif ($null -ne $meta -and $null -ne $meta.regex) {
                $pattern = [string]$meta.regex
                $expectedText = "regex: $pattern"
                $actualText = $stdoutNorm
                if ($stdoutNorm -match $pattern) {
                    $status = "PASS"
                    $detail = "regex OK"
                } elseif ($null -ne $meta.skipOnStderrRegex -and $run.Stderr -match [string]$meta.skipOnStderrRegex) {
                    $status = "SKIP"
                    $reason = [string]$meta.skipReason
                    $detail = $reason
                } else {
                    $status = "FAIL"
                    $reason = "regex no matcheo: $pattern"
                    $detail = $reason
                }
            }
            # --- Comparacion normal contra .expect.
            else {
                if (-not (Test-Path $c.Expect)) {
                    $status = "FAIL"
                    $reason = "falta el oraculo .expect"
                    $actualText = $stdoutNorm
                    $detail = $reason
                } else {
                    $expectedText = ConvertTo-NormalizedText (Read-Utf8Text $c.Expect)
                    $actualText = $stdoutNorm
                    if ($expectedText -ceq $actualText) {
                        $status = "PASS"
                        $detail = Get-ShortLine $stdoutNorm
                    } else {
                        $status = "FAIL"
                        $reason = Get-FirstDiffDetail -Expected $expectedText -Actual $actualText
                        $detail = $reason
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
        Write-Host ("{0,-40} {1,-6} {2,-5} {3}" -f $c.Id, $status, $exitDisplay, $detail)

        $results += [pscustomobject]@{
            case        = $c.Id
            backend     = $be
            status      = $status
            expected    = $expectedText
            actual      = $actualText
            stderr      = $stderrText
            duration_ms = $durationMs
            exit_code   = $exitCode
            reason      = $reason
        }
    }

    Write-Host ""
    Write-Host ("Resumen [{0}]: {1} PASS, {2} FAIL, {3} SKIP ({4} casos)" -f $be, $pass, $fail, $skip, $cases.Count)
    Write-Host ""
}

if ($Json) {
    $jsonPath = Join-Path $script:Here "results.json"
    $jsonText = ConvertTo-Json -InputObject @($results) -Depth 5
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($jsonPath, $jsonText + "`n", $utf8NoBom)
    Write-Host "JSON: $jsonPath"
}

if ($totalFail -gt 0) {
    exit 1
}
exit 0
