#!/bin/bash
# 在 win188 桌面会话（schtasks /it）里跑 wininfo.ps1 <action>，输出 JSON（win-selftest.mjs 的 --helper 默认用它）
A=${1:-info}
D="$(cd "$(dirname "$0")" && pwd)"
printf '\xef\xbb\xbf' | cat - "$D/wininfo.ps1" > /tmp/wininfo-bom.ps1
scp -q /tmp/wininfo-bom.ps1 win188:C:/Users/Administrator/Downloads/wininfo.ps1
ssh win188 "del C:\\Users\\Administrator\\Downloads\\wininfo.json 2>nul & schtasks /create /f /tn ppwi /ru Administrator /it /sc once /st 23:59 /tr \"powershell -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File C:\\Users\\Administrator\\Downloads\\wininfo.ps1 $A\" >nul && schtasks /run /tn ppwi >nul" >/dev/null 2>&1
for i in $(seq 1 40); do out=$(ssh win188 'type C:\Users\Administrator\Downloads\wininfo.json 2>nul'); [ -n "$out" ] && break; sleep 0.5; done
ssh win188 'schtasks /delete /f /tn ppwi >nul' >/dev/null 2>&1
echo "$out" | tr -d '\r'
