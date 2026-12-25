# Examples

`agentdctl.py` lets you test `agentd` from the terminal.

## Before you start

Make sure `agentd` is already running and listening on D-Bus, and that you have `python3-dbus` and `python3-gi` installed.

## Start and log in

Run the script:

```sh
./agentdctl.py
```

Add your provider's API key, list saved providers, and pick a provider and model:

```text
/login https://api.example.com/v1/chat/completions default
/providers
/use 1 your-model-name
```

You can switch models anytime with `/model another-model`.

## Chat and share history

Type any message to chat with the model:

```text
Hello!
```

By default, earlier messages are not sent to the provider. Turn history sharing on or off for the current chat with:

```text
/share on
/share off
```

## Give access to a workspace folder

You can give the model access to a folder for one question at a time. Put quotes around the folder path if it has spaces.

For read-only access (list and read files):

```text
/read /path/to/folder What files are in here?
```

For read and write access (list, read, create, and edit files):

```text
/write /path/to/folder Create a hello.txt file
```

Before any file is created or changed, `agentdctl.py` shows what the model wants to do. Type `/approve` to allow it or `/deny` to block it within 2 minutes.

Type `/help` to see all commands.
