# pi-acp-bridge 一键构建脚本
# 编译 release exe 并同步权限扩展到 exe 同目录（Zed 按 command 路径直接调用）
param([switch]$Debug)

$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

$profile = if ($Debug) { "dev" } else { "release" }

# 若 exe 被运行中的 Zed 占用，rename 旧文件腾出文件名（运行中进程不受影响）
$exePath = if ($Debug) { "target\debug\pi-acp-bridge.exe" } else { "target\release\pi-acp-bridge.exe" }
if (Test-Path $exePath) {
  $oldPath = "$exePath.old"
  try {
    if (Test-Path $oldPath) { Remove-Item $oldPath -Force }
    Rename-Item $exePath (Split-Path $oldPath -Leaf) -ErrorAction Stop
    Write-Host "旧 exe 已重命名为 .old（运行中的进程继续用它）"
  } catch {
    Write-Host "无法重命名 $exePath（可能正被运行）：请先关闭 Zed 中的 pi-sessions 线程后重试" -ForegroundColor Yellow
  }
}

cargo build $(if ($Debug) { "" } else { "--release" })
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$targetDir = if ($Debug) { "target\debug" } else { "target\release" }
New-Item -ItemType Directory -Force "$targetDir\extension" | Out-Null
Copy-Item "extension\zed-permission.ts" "$targetDir\extension\" -Force

Write-Host ""
Write-Host "构建完成：$targetDir\pi-acp-bridge.exe"
Write-Host "权限扩展：$targetDir\extension\zed-permission.ts"
Write-Host ""
Write-Host "Zed settings.json 配置（agent_servers）示例："
Write-Host '  "pi-sessions": { "type": "custom", "command": "<本机绝对路径>\pi-acp-bridge.exe", "args": [] }'
