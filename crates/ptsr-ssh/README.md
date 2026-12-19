# ptsr-ssh

Async SSH and SFTP for the PTSR desktop. The caller selects the endpoint, manages host pins and handles user interaction. The library does not launch Node.js or the system SSH client.

## Connection flow

1. `Endpoint::new(host, port)` uses the **exact** supplied host text and port as the pin identity. Persist that pair with `HostPin::key()` (an OpenSSH public key, not only the fingerprint).
2. For an unknown endpoint, `probe_host_key(&endpoint)` rejects the handshake and returns a `HostProbe` with the observed SHA-256 fingerprint and public key. Show the fingerprint and ask the user to verify it. Only after explicit approval call `HostProbe::approve()` and store the pin. For an existing endpoint, reconstruct `HostPin::new(endpoint, public_key)` from storage; never replace it automatically.
3. `connect_verified(&endpoint, &pin)` opens a fresh connection. `WrongPinEndpoint` and `HostKeyMismatch` are terminal for this attempt; do not retry unpinned or use the mismatch fingerprint as an implicit replacement.
4. After verification, `verified.authenticate(username, || async { ... })` invokes the credential source. Return `Credential::password(...)`, `Credential::PrivateKey(...)`, or `Credential::KeyFile { path, passphrase, expected_fingerprint }`. A failed method never falls back to another one. The caller implements cancellation of its own prompt by dropping the future or returning `Error::Cancelled`.
5. The returned `Session` can open one `Pty` and one `TransferSession` concurrently on the same authenticated SSH connection. `Pty` exposes `write`, `read`, `resize`, and `close`. Use `tokio::select!` against UI input and `Pty::read()`, then perform a write or resize in the selected input branch. `PtyEvent` returns bytes; the UI carries incomplete UTF-8/VT sequences between events. End the loop on `PtyEvent::Closed`.

### Other connection options

- `authenticate_interactive` passes each valid keyboard-interactive round to the caller. An informational round requires zero answers; a field answered with an empty string requires one. The library does not display a system prompt or guarantee that a server uses multiple factors.
- `authenticate_agent` opens a local agent only on explicit request after host verification. It requires exactly one public-key identity and checks approval again before asking the agent to sign. It does not forward the agent.
- `JumpRoute` connects through one or two selected SSH gateways without opening a gateway shell or falling back to a direct connection. Cancellation already signalled at `connect` prevents the forwarding request. Once sent, the request may have reached the destination before cancellation.
- On the authenticated session, `mux_inventory`, `mux_create` and `mux_attach` use remote commands to manage terminal sessions. Terminal emulation belongs to the caller.

## File transfers

`read_dir` returns the canonical path and UTF-8 entries with optional size, mode, and time. `upload(local_file, remote_dir, basename)` and `download(remote_file, local_dir, basename)` publish a new file without overwriting an existing entry. Upload writes only to an exclusively created private stage, then uses SFTP v3 no-replace `RENAME` (requires a conforming server). Download publishes the private local stage using no-clobber persistence; it fails if the filesystem cannot provide no-clobber publication. Neither operation offers replacement or chooses a different name silently.

Interrupted downloads keep up to 16 private partials in the current SFTP session. Each retry compares every existing byte with the remote source, then appends the remaining bytes using that same remote handle. This can reread the entire prefix over the network. A different session or a restarted client begins with a fresh private file, never by adopting or cleaning up a matching filename. The server path and attributes are rechecked before no-clobber publication; this does not guarantee a snapshot of a file undergoing concurrent remote writes.

File size and directory entry caps default to 1 GiB and 10,000 respectively; configurable via `TransferLimits`, with hard ceilings of 1 TiB and 100,000. The client handles one SFTP operation at a time, reads in 32 KiB chunks, and caps an incoming SFTP packet at 256 KiB. Transfer steps have timeouts. Cancel a transfer by dropping its future; the worker finishes the outstanding request and tries to clean up its stage before serving the next operation. Close SFTP before disconnecting SSH if cleanup must complete. `PublishUnconfirmed` means the remote rename may already have completed; rediscover the destination rather than retrying automatically. `Cleanup` means remote cleanup could not be confirmed, for example after transport loss. The library does not delete the destination during cleanup.

### Saving an edited document

`save_text` preserves the original encoding. `save_text_as` replaces the same remote file using the selected encoding. Both require a snapshot from this SFTP session and server support for POSIX rename. A detected conflict stops the save, but another writer can still change the file between the last check and the rename. If the acknowledgement is lost, check the remote file before retrying. Ordinary uploads still refuse to overwrite files.

The desktop also requires a protected recovery copy before it starts a save. In this preview the Linux editor cannot save back to the server. This does not disable SFTP transfers. See [data protection and recovery](../../SECURITY.md).

## QA

`tests/fixture.cjs` is test-only. It starts an independent npm `ssh2` server on `127.0.0.1:0`, uses fresh synthetic Ed25519 keys, and implements an in-memory SFTP service. It attaches a synthetic child to a real OS PTY (`node-pty`, Windows ConPTY in the lab). The child echoes typed text and measures its TTY size before and after the SSH window change. It does not start a system shell.

Follow the [Windows x64 SSH fixture setup](../../qa/fixture/README.md) in a clean source tree. It installs the test dependencies, sets the module paths and runs the loopback and controller suites. Node.js is not a dependency of the native client.

The tests cover password and selected Ed25519 logins, a synthetic agent, keyboard-interactive rounds and gateway connections. They do not establish interoperability with a system agent, RSA keys or encrypted key files.
