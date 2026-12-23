# Independent FreeRDP test peer

`wheel-peer.c` and `runtime-lock.win32-x64.json` are byte-for-byte Git blobs from the public **FASTCHIP/portico** tag `v0.1.0-19.ru.preview` (commit `ca126ee3da1b32e48e8b14905302d60cd2400933`). Original paths: `scripts/security-qa/wheel-peer.c` and `native/rdp/runtime-lock.win32-x64.json`. The fixture is MIT; it is not part of the Rust client. The lock lists separately licensed inputs for the test peer, not dependencies of the shipped client.

For the optional Windows interoperability test, prepare the matching MinGW SDK (headers, import libraries, OpenSSL) and the **complete** pinned `win32-x64` directory. The SDK used for compiling the peer and the DLL directory used for running it are separate inputs. No unpacked SDK or DLLs are tracked. Use a scratch directory you own; the harness removes its temporary key and server data after each run. No Windows account or trust-store change is required.

```powershell
cargo build --locked --release
python qa/windows-freerdp-smoke.py --client target/release/ptsr-rdp.exe --sdk $sdk --gcc $gcc --runtime $runtime --work $scratch
```

The client runs without the SDK or fixture runtime on its `PATH`. The harness generates two independent, short-lived, self-signed RSA server leaves (A and B), with `localhost` and `127.0.0.1` SANs, `serverAuth`, and `CA:false`. Each disposable client trust directory contains exactly one `server-cert.der`. After two unauthenticated X.224 negotiations, the harness checks these TLS outcomes on the same loopback port:

| Server leaf | Explicit trust | Expected client result |
| --- | --- | --- |
| A | A | exit 0, `RDP_TLS_VERIFIED`, `certificate=pinned`, `authenticated=false` |
| A (repeat) | A | same result on a fresh connection |
| B | A (unchanged) | exit 1, empty stdout, stderr starts with `RDP_TLS_REJECTED` |
| B | B (separate directory) | exit 0, `RDP_TLS_VERIFIED`, `certificate=pinned`, `authenticated=false` |

The rotation replaces the peer's own `server.crt` and `server.key` between connections, without a restart or port change; the fixture opens them on accept. The harness compares the synthetic home tree and file hashes after each attempt to detect a persisted change to either pin or additional files. Its JSON reports the six TCP accepts, zero `QA_LOGIN` callbacks and zero `QA_READY` events counted from the peer log, not inferred from client output. Those counters do **not** measure TLS application bytes. The harness stops the peer and removes the temporary keys and profiles, including on failure; it never includes private keys in the JSON.

## SSH: отдельная установка для тестов Windows x64

Клиенту Node.js не нужен. Для проверки SSH используйте чистую копию проекта и отдельный профиль со своим кэшем npm. Не копируйте файлы из установленного приложения. Из корня подготовленной копии в одноразовом PowerShell:

```powershell
$env:PTSR_QA_NODE = (Get-Command node.exe -CommandType Application).Source
$fixture = (Resolve-Path .\qa\fixture).Path
$npmCli = Join-Path (Split-Path -Parent $env:PTSR_QA_NODE) 'node_modules\npm\bin\npm-cli.js'
if (-not (Test-Path -LiteralPath $npmCli -PathType Leaf)) { throw 'Use Node.js with bundled npm' }
& $env:PTSR_QA_NODE $npmCli ci --prefix $fixture --ignore-scripts --omit=optional --no-audit --no-fund
if ($LASTEXITCODE) { throw 'npm ci failed' }
$env:PTSR_QA_SSH2 = Join-Path $fixture 'node_modules\ssh2'
$env:PTSR_QA_NODE_PTY = Join-Path $fixture 'node_modules\node-pty'
& $env:PTSR_QA_NODE (Join-Path $fixture 'check-ssh.cjs')
if ($LASTEXITCODE) { throw 'SSH fixture check failed' }
cargo test --locked -p ptsr-ssh -p ptsr-app --test loopback --test controller -- --test-threads=2
if ($LASTEXITCODE) { throw 'SSH tests failed' }
```

Для `npm ci --offline` нужен заранее заполненный кэш всех семи закреплённых архивов. Пустому кэшу без этих архивов нужен доступ к реестру. Проверка разрешения модулей не заменяет проверку целостности при установке. Рецепт использует готовый модуль PTY для Windows x64 без запуска установочных скриптов; на Linux эта сборка не проверена. Не включайте `node_modules` в исходники или пакеты клиента.

Для полной оконной проверки ZIP подготовьте этот же стенд рядом со скриптами проверки. В `verify-windows-preview-archive.py` для `desktop-preview.N` и `preview-r5` передайте `--ssh2 $env:PTSR_QA_SSH2`. До первого окна проверяется локальная установка; общий тестовый SSH-сервер получает пути к обоим пакетам, клиент — нет. Для `--manifest-only` они не требуются. Проверка архива и запуск сервера сами по себе не подтверждают вход или работу окон.

## Проверка без окон на двух платформах

Для каждого запуска нужна новая одноразовая копия одной проверенной ревизии, чистое окружение без ключей, отдельные домашний и временный каталоги, абсолютный `CARGO_HOME` и новый каталог результатов вне дерева. Команды ниже выполняются из корня. Нужны Python 3.11+, Git и Rust с инструментами сборки целевой платформы. При ошибке любого шага остановитесь. Журналы могут содержать локальные пути: не публикуйте их автоматически.

* Windows x64: откройте среду разработки MSVC x64 с Windows SDK (`RC` или `rc.exe`), установите `rustfmt`, `clippy`, Node.js x64 с комплектным npm и задайте отдельный `npm_config_cache`. В чистой копии **до** ручной установки SSH-стенда выполните `python -I -B tools/check-windows-ci.py ..\report-win`. Скрипт сам восстановит и проверит шесть пакетов с локальными правками, выполнит `npm ci`, проверит стенд SSH, тесты Python, форматирование, Clippy, сборку примера, тесты workspace и отдельный `offline-core`. Для `--offline` заранее заполните оба кэша с учётом обоих Cargo.lock, шести исходных архивов и всех семи npm-пакетов. Итог: `headless.json`.
* Linux x86_64: от непривилегированного пользователя в среде сборки без дисплея выполните по порядку `python3 -I -B tools/prepare-rdp-deps.py --download`, `python3 -I -B tools/prepare-rdp-deps.py --check`, `cargo fetch --locked`, затем `python3 -I -B tools/check-linux-ci.py ../report-linux`. При полностью подготовленных автономных кэшах уберите `--download` и добавьте `--offline` к `fetch`. Драйвер использует `--frozen`, проверяет семь библиотек и отдельно `diagnostics` и `protected_preview` приложения. Нужны `tools/` и оба файла `crates/ptsr-app/tests/{diagnostics,protected_preview}.rs`: одного RPM Source0 недостаточно. Итог: `linux.json`.

Команда ниже сверяет версию каждого отчёта с Cargo.toml и PREVIEW_BUILD подготовленной копии. Сопоставьте `desktop.source_sha256` (пути и байты состава Source0 плюс `diagnostics.rs`) и `desktop.version` в обоих отчётах. Хеши исполняемых файлов относятся к разным платформам. Совпадение входов не проверяет весь checkout: отдельно сверьте полный SHA коммита в двух успешных заданиях CI. Ни один отчёт не подтверждает работу окон, системного буфера, оборудования, независимого RDP-сервера или установку пакета. `NOT RUN` означает отсутствие проверки, а не успех. Эти команды ничего не публикуют.

### Привязка `protected_preview` и `diagnostics` к запуску

Сразу после успешного запуска на каждой платформе независимо зафиксируйте SHA-256 тестовой программы `target/debug/deps/protected_preview-*` из события Cargo и **исходного** журнала (по байтам, без изменения переводов строк). Используйте ровно одну тестовую программу, не файл `.d`. Зафиксируйте также SHA-256 тестовой программы `diagnostics` каждой платформы, на Linux — её путь из Cargo относительно `target/` (`debug/deps/diagnostics-…`) и SHA-256 исходного stdout `diagnostics.log`. Сохраните все значения отдельно от каталогов результатов. Не берите их из JSON или из проверяемых файлов `*.sha256`.

В одном каталоге с `headless.json` оставьте `workspace.log`, `windows-preview.sha256` и `windows-diagnostics.sha256`, с `linux.json` — `protected_preview.log`, `linux-preview.sha256`, `diagnostics.log` и `linux-diagnostics.sha256`. Переносите только в закрытую среду проверки: журнал Windows содержит пути. Из корня подготовленной копии той же ревизии запустите команду, подставив независимые хеши (64 строчные шестнадцатеричные цифры):

```powershell
python -I -B tools/ci-desktop.py ../report-win/headless.json ../report-linux/linux.json --windows-preview-sha256 $winTest --windows-log-sha256 $winLog --linux-preview-sha256 $linuxTest --linux-log-sha256 $linuxLog --windows-diagnostics-sha256 $winDiag --linux-diagnostics-sha256 $linuxDiag --linux-diagnostics-path $linuxDiagPath --linux-diagnostics-log-sha256 $linuxDiagLog
if ($LASTEXITCODE) { throw 'Интеграционная проверка не пройдена' }
```

Проверяются входы и полные результаты двух интеграционных целей. Это не подпись, не проверка всей описи и не доказательство происхождения переданных хешей.
