# Executed by the production current-user broker in a disposable workspace.
$ErrorActionPreference = 'Stop'
function Available([string]$name) {
    if (Get-Command $name -ErrorAction SilentlyContinue) { return $true }
    [Console]::WriteLine("UNAVAILABLE $name")
    return $false
}
function Check([string]$label) {
    if ($LASTEXITCODE -ne 0) { throw "$label failed: $LASTEXITCODE" }
    [Console]::WriteLine("PASS $label")
}
if ($env:GH_TOKEN -or $env:OPENAI_API_KEY) { throw 'inherited credential' }
if (Available 'python.exe') {
    python.exe -m venv '.venv'; Check 'venv'
    & .\.venv\Scripts\python.exe -m pip --version; Check 'pip'
    & .\.venv\Scripts\python.exe -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); s.listen(); c=socket.create_connection(s.getsockname()); a,_=s.accept(); c.sendall(b"x"); assert a.recv(1)==b"x"'; Check 'python loopback'
}
if (Available 'node.exe') {
    '{"scripts":{"test":"node test.js"}}' | Set-Content -Encoding ascii package.json
    'if (2 + 2 !== 4) process.exit(1)' | Set-Content -Encoding ascii test.js
    npm.cmd test; Check 'npm script'
    if (Available 'tsc.cmd') {
        'const value: number = 42; if(value!==42) throw Error()' | Set-Content -Encoding ascii typed.ts
        tsc.cmd typed.ts; Check 'tsc'
        node.exe typed.js; Check 'typescript output'
    } elseif ($env:PATH -like '*\ts\node_modules\.bin*') { throw 'provisioned TypeScript missing' }
}
foreach ($cc in @('gcc.exe','g++.exe')) {
    if (Available $cc) {
        'int main(void){return 0;}' | Set-Content -Encoding ascii test.c
        & $cc test.c -o generated.exe; Check $cc
        & .\generated.exe; Check 'generated executable'
    }
}
if (Available 'cargo.exe') {
    cargo.exe new --offline --vcs none --bin fixture; Check 'cargo new'
    cargo.exe build --offline --manifest-path fixture/Cargo.toml; Check 'cargo build'
    cargo.exe test --offline --manifest-path fixture/Cargo.toml; Check 'cargo test'
    & .\fixture\target\debug\fixture.exe; Check 'cargo output'
}
if (Available 'go.exe') {
    'package main; func main() {}' | Set-Content -Encoding ascii main.go
    go.exe build -o gotest.exe main.go; Check 'go build'
    & .\gotest.exe; Check 'go output'
}
if (Available 'javac.exe') {
    'class Example {public static void main(String[] args) {}}' | Set-Content -Encoding ascii Example.java
    javac.exe Example.java; Check 'javac'
    java.exe Example; Check 'jvm'
}
if (Available 'dotnet.exe') {
    dotnet.exe new console -o demo; Check 'dotnet new'
    dotnet.exe run --project demo; Check 'dotnet run'
}
$bash = Join-Path $env:ProgramFiles 'Git\bin\bash.exe'
if (Test-Path $bash) {
    & $bash --noprofile --norc -c 'echo ok > bash-proof; cat bash-proof'; Check 'Git Bash'
} else { [Console]::WriteLine('UNAVAILABLE Git Bash') }
foreach ($tool in @('blood.exe','rattle.exe')) {
    if (Available $tool) { & $tool --version; Check "$tool version only" }
}
