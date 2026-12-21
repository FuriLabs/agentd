# agentd

agentd is a user daemon for FuriOS. Applications use it to talk to AI
providers and keep chat history over D-Bus.

## D-Bus methods

- Session bus: `io.furios.Agent`
- Object: `/io/furios/Agent`
- Interface: `io.furios.Agent1`

Unchecked methods are planned. Their names may change.

- [x] `StoreCredential`
- [x] `HasCredential`
- [x] `UpdateCredential`
- [x] `RemoveCredential`
- [x] `ListProviders`
- [x] `PingProvider`
- [x] `SwitchProvider`
- [x] `OpenSession`
- [x] `CloseSession`
- [x] `ExportSession`
- [x] `ImportSession`
- [x] `CompactSession`
- [x] `Send`
- [x] `SendWithReadOnlyWorkspace`
- [ ] `Ask`
- [ ] `GetUsageInfo`
- [ ] `ListRuns`
- [ ] `CancelRun`

## Adding a provider key

1. Call `memfd_create("key", MFD_ALLOW_SEALING | MFD_CLOEXEC)`.
2. Write the API key to the file descriptor. Leave out the trailing newline.
3. Call `fcntl(fd, F_ADD_SEALS, F_SEAL_WRITE | F_SEAL_GROW | F_SEAL_SHRINK)`.
4. Call `StoreCredential(endpoint, profile, fd)`. Pass the descriptor as a
   D-Bus Unix FD, not as an integer. Use the full chat endpoint URL.
5. Close your copy of the descriptor after the call.

## Security

- agentd runs as the user, without root privileges.
- Applications pass separate directory file descriptors for chat history
  and workspace access. Replacing a directory at its old path cannot
  redirect access.
- File tools use `openat2()` to stay inside the workspace. They cannot
  follow symlinks or cross mount points.
- Workspace access is read-only and lasts one turn. Tool results go to
  the provider and the chat history.
- Only the D-Bus connection that opened a session can use it. Each request
  needs consent to share saved history.
- API keys arrive through sealed file descriptors and are stored in the
  user's Secret Service keyring. D-Bus clients cannot read them back.
- The command sandbox uses Bubblewrap and systemd to limit file access,
  memory, process count and run time. Shell access is not available over
  D-Bus. Network isolation does not work on FuriPhone Radon kernel 4.19.325.
