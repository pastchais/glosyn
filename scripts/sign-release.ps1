param(
    [string]$GenerateKey,
    [switch]$PublicKeyHex,
    [string]$KeyFile,
    [string]$SignFile,
    [string]$OutSig
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

function Invoke-SignHelper([string[]]$ToolArgs) {
    Push-Location -LiteralPath $root
    try {
        $output = & cargo run --locked --quiet --example sign_release -- @ToolArgs
        if ($LASTEXITCODE -ne 0) {
            throw "sign_release 执行失败 ($LASTEXITCODE)"
        }
        return $output
    } finally {
        Pop-Location
    }
}

if ($GenerateKey) {
    Invoke-SignHelper @('generate', $GenerateKey)
    exit 0
}

if ($PublicKeyHex) {
    if (-not $KeyFile) { throw "使用 -PublicKeyHex 时必须指定 -KeyFile" }
    Invoke-SignHelper @('pubkey', $KeyFile)
    exit 0
}

if ($SignFile) {
    if (-not $KeyFile -or -not $OutSig) {
        throw "使用 -SignFile 时必须同时指定 -KeyFile 和 -OutSig"
    }
    Invoke-SignHelper @('sign', $KeyFile, $SignFile, $OutSig)
    exit 0
}

throw "请指定操作模式：-GenerateKey <path>、-PublicKeyHex -KeyFile <pem> 或 -SignFile <file> -OutSig <sig> -KeyFile <pem>"
