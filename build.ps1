# リリースビルドして %LOCALAPPDATA%\Programs\LiveCaption に配置し、デスクトップにショートカットを作る。
# pwsh から実行すること（-run を付けると配置後に起動する）
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# target ディレクトリは CARGO_TARGET_DIR や .cargo/config.toml で変えられるので、cargo に聞く
$targetDir = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
$src = Join-Path $targetDir "release\live-caption.exe"
$dstDir = Join-Path $env:LOCALAPPDATA "Programs\LiveCaption"
New-Item -ItemType Directory -Force $dstDir | Out-Null

$running = Get-Process live-caption -ErrorAction SilentlyContinue
if ($running) { $running | Stop-Process -Force; Start-Sleep -Milliseconds 300 }

$exe = Join-Path $dstDir "live-caption.exe"
Copy-Item $src $exe -Force
Write-Host "Installed: $exe"

# アイコン（exe は画像リソースを持たないので .ico を書き出す）とデスクトップのショートカット
$ico = Join-Path $dstDir "live-caption.ico"
Start-Process $exe -ArgumentList "--write-icon", "`"$ico`"" -Wait
$lnk = Join-Path ([Environment]::GetFolderPath("Desktop")) "Live Caption.lnk"
$sh = New-Object -ComObject WScript.Shell
$sc = $sh.CreateShortcut($lnk)
$sc.TargetPath = $exe
$sc.WorkingDirectory = $dstDir
$sc.IconLocation = "$ico,0"
$sc.Description = "会議の字幕（Soniox リアルタイム）"
$sc.Save()
Write-Host "Shortcut: $lnk"

if ($args -contains "-run") { Start-Process (Join-Path $dstDir "live-caption.exe") }
