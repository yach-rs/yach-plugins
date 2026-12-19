# Yach Plugins

Build standalone plugins for Yach. Use **OpenCode Priority Agents** to view and reorder agent and profile priorities from Chat.

## Installation

Build the native executable from the repository root:

```sh
make build
```

## Quick Start

1. Open **Workshop → App → Harnesses → Plugins** in Yach.
2. Add the absolute path to `target/release/opencode-priority-agents` and enable it.
3. Open an OpenCode conversation and select **Plugins** in the Chat sidebar.

## Usage

Run `/change-agents-priority` in Chat. Choose an agent or profile, then choose which entry moves first.

Keep `agents/priority.yaml` in OpenCode’s configuration directory. For a custom location, set `OPENCODE_CONFIG_DIR` in Yach’s launch environment.

## Plugins in this repository

| Plugin | What it does | Feature doc |
|---|---|---|
| [`opencode-priority-agents`](crates/opencode-priority-agents/) | Reorder agent and profile priorities from Chat. | — |
| [`opencode-magic-context`](crates/opencode-magic-context/) | Shows a Magic Context sidebar and commands in OpenCode chats. | [docs/opencode-magic-context.md](docs/opencode-magic-context.md) |

## Writing a Plugin

A plugin is an executable that exchanges JSON lines with Yach over stdio. Read the [plugin protocol](docs/plugin-protocol.md) for the messages, sidebar nodes, colors, commands and claims.

## Contributing

Run the full validation gate before submitting changes:

```sh
make zedy
```

## License

[Apache 2.0](LICENSE)
