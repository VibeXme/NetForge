# Puts yt-dlp, ffmpeg, 7-Zip and aria2 into tools\. Each file is checked before it is used.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$tools = [IO.Path]::GetFullPath("$PSScriptRoot\..\tools")
$ytDlp = '4ecf269cf8d492df9a1e5c8b52658a2b531bb18cb7739045229707fa3d8c76b6'
function Test-Hash($file, $hash) { (Test-Path $file) -and (Get-FileHash $file -Algorithm SHA256).Hash -eq $hash }

New-Item -ItemType Directory -Force $tools | Out-Null
$aria2 = '67d015301eef0b612191212d564c5bb0a14b5b9c4796b76454276a4d28d9b288'
$sevenHash = '8e060d5a418d7f546bfe731676c8eccf7955f529f17b15a33bf4059200c37e49'

$temp = Join-Path ([IO.Path]::GetTempPath()) "netforge-$([guid]::NewGuid())"
New-Item -ItemType Directory $temp | Out-Null
try {
    if (-not (Test-Hash "$tools\yt-dlp.exe" $ytDlp)) {
        Invoke-WebRequest -UseBasicParsing 'https://github.com/yt-dlp/yt-dlp/releases/download/2026.12.12/yt-dlp.exe' -OutFile "$temp\yt-dlp.exe"
        if (-not (Test-Hash "$temp\yt-dlp.exe" $ytDlp)) { throw 'yt-dlp.exe has the wrong checksum' }
        Move-Item -Force "$temp\yt-dlp.exe" $tools
    }
    if (-not ((Test-Path "$tools\ffmpeg.exe") -and (Test-Path "$tools\ffprobe.exe"))) {
        # These builds are only kept as "latest", so the checksum comes from the same release page.
        $from = 'https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest'
        $zip = 'ffmpeg-master-latest-win64-gpl.zip'
        Invoke-WebRequest -UseBasicParsing "$from/$zip" -OutFile "$temp\$zip"
        Invoke-WebRequest -UseBasicParsing "$from/checksums.sha256" -OutFile "$temp\sums.txt"
        $line = Get-Content "$temp\sums.txt" | Where-Object { $_ -match "\s\*?$([regex]::Escape($zip))$" } | Select-Object -First 1
        if (-not $line -or -not (Test-Hash "$temp\$zip" ($line -split '\s+')[0])) { throw 'ffmpeg has the wrong checksum' }
        Expand-Archive "$temp\$zip" "$temp\ffmpeg"
        Get-ChildItem "$temp\ffmpeg" -Recurse -Include ffmpeg.exe, ffprobe.exe | Copy-Item -Destination $tools -Force
        Get-ChildItem "$temp\ffmpeg" -Recurse -Include LICENSE* | Select-Object -First 1 | Copy-Item -Destination "$tools\ffmpeg-license.txt" -Force
    }
    # The checksum covers the whole setup file, so only its version is compared later.
    if (-not (Test-Path "$tools\7z.dll") -or (Get-Item "$tools\7z.exe" -ErrorAction Ignore).VersionInfo.FileVersion -ne '26.07') {
        Invoke-WebRequest -UseBasicParsing 'https://github.com/ip7z/7zip/releases/download/26.07/7z2607-x64.exe' -OutFile "$temp\7z-setup.exe"
        if (-not (Test-Hash "$temp\7z-setup.exe" $sevenHash)) { throw '7-Zip has the wrong checksum' }
        # The setup file is itself a 7z archive, which Windows' own tar can open.
        New-Item -ItemType Directory "$temp\7z" | Out-Null
        & "$env:SystemRoot\System32\tar.exe" -xf "$temp\7z-setup.exe" -C "$temp\7z" 7z.exe 7z.dll License.txt
        if ($LASTEXITCODE) { throw '7-Zip could not be unpacked' }
        Copy-Item -Force "$temp\7z\7z.exe", "$temp\7z\7z.dll" $tools
        Copy-Item -Force "$temp\7z\License.txt" "$tools\7zip-license.txt"
    }
    if (-not ((Test-Path "$tools\aria2c.exe") -and (Test-Path "$tools\aria2-license.txt"))) {
        $name = 'aria2-1.37.0-win-64bit-build1'
        Invoke-WebRequest -UseBasicParsing "https://github.com/aria2/aria2/releases/download/release-1.37.0/$name.zip" -OutFile "$temp\aria2.zip"
        if (-not (Test-Hash "$temp\aria2.zip" $aria2)) { throw 'aria2 has the wrong checksum' }
        Expand-Archive "$temp\aria2.zip" "$temp\aria2"
        Copy-Item -Force "$temp\aria2\$name\aria2c.exe" $tools
        Get-Content "$temp\aria2\$name\COPYING", "$temp\aria2\$name\LICENSE.OpenSSL" | Set-Content "$tools\aria2-license.txt"
    }
} finally { Remove-Item -Recurse -Force $temp }
Write-Host "Ready: $((Get-ChildItem $tools -Filter *.exe).Name -join ', ')"
