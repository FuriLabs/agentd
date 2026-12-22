# agentd

agentd is a user daemon for FuriOS. Applications use it to talk to AI
providers and keep chat history over D-Bus.

## D-Bus methods

Session bus name: `io.furios.Agentd`. Paths start at `/io/furios/Agentd`.

| Interface | Path | Methods |
| --- | --- | --- |
| `io.furios.Agentd` | Root | `CreateChat`, `OpenChat`, `ListChats`, `CloseChat` |
| `io.furios.Agentd.Provider` | `Provider` | `ListProviders`, `PingProvider`, `HasCredential`, `StoreCredential`, `UpdateCredential`, `RemoveCredential` |
| `io.furios.Agentd.Tool` | `Tool` | `ListTools` |
| `io.furios.Agentd.Chat` | `Chat/chat1`, etc. | `SwitchProvider`, `Ask`, `AskWithReadOnlyWorkspace`, `AmendPrompt`, `Cancel`, `GetResult`, `GetUsageInfo`, `Compact`, `Export`, `Import` |

Keep one connection open. Use the path returned by `CreateChat` or `OpenChat`.
Select a provider and set `AgentModel`. Subscribe to signals before calling
`Ask` or `Compact`. Both return a run ID. Watch `RunStatus` and listen for
`RunCompleted`, `RunFailed` or `RunCancelled`. `GetResult` keeps the latest
result until the next run or close. `GetUsageInfo` reports context bytes.

`AmendPrompt` accepts one extra instruction before the first reply is processed.
It replaces the draft with a new answer. `MessageDelta` is provisional.
Cancellation takes effect at a safe stopping point.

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
