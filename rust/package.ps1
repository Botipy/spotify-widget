# Z gotowego exe robi pliki wydania: dist\Spotify-Widget-Setup-X.Y.Z.exe + latest.yml (format rozumiany przez stary i nowy updater).
param([string]$Tag = '', [string]$Out = "$PSScriptRoot\dist")
$ErrorActionPreference = 'Stop'

$version = (Select-String -Path "$PSScriptRoot\Cargo.toml" -Pattern '^version = "(.+)"$').Matches[0].Groups[1].Value
if ($Tag -and $Tag -ne "v$version") { throw "Tag $Tag nie zgadza sie z wersja w Cargo.toml ($version)" }

# Linux (Electron) bierze wersję z package.json: oba wydania muszą mieć ten sam numer
$node = (Get-Content "$PSScriptRoot\..\package.json" -Raw | ConvertFrom-Json).version
if ($node -ne $version) { throw "package.json ma wersje $node, a Cargo.toml $version" }

New-Item -ItemType Directory -Force $Out | Out-Null
$name = "Spotify-Widget-Setup-$version.exe"
Copy-Item "$PSScriptRoot\target\release\spotify-widget.exe" "$Out\$name" -Force

$stream = [IO.File]::OpenRead("$Out\$name")
try { $sha = [Convert]::ToBase64String([Security.Cryptography.SHA512]::Create().ComputeHash($stream)) } finally { $stream.Dispose() }
$size = (Get-Item "$Out\$name").Length
$date = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ')

$yml = "version: $version`nfiles:`n  - url: $name`n    sha512: $sha`n    size: $size`npath: $name`nsha512: $sha`nreleaseDate: '$date'`n"
[IO.File]::WriteAllText("$Out\latest.yml", $yml)
"$name ($size B)"
