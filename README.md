# dms-claude-usage

Claude Code usage for [DankMaterialShell](https://github.com/AvengeMedia/DankMaterialShell).

<p align="center"><img src="docs/panel.png" width="440" alt="Claude usage panel with session and weekly limits, token counts and chart"></p>

- **Plan limits in the bar:** a ring with your 5-hour session usage (or the weekly one, or both).
- **Pace:** a marker shows where usage would be if spread evenly over the window, and a line warns “At this pace: limit in 1h 20m”.
- **Reset times** for the session and the week.
- **Local token counts** for today, this week and this month, a 14-day chart and a per-model breakdown.
- **API-equivalent cost:** what the same tokens would cost on the pay-as-you-go API (LiteLLM prices, refreshed daily in the background).

## How it works

A Rust helper prints one JSON object:

- Limits come from the endpoint Claude Code's `/usage` uses. The OAuth token is read from `~/.claude/.credentials.json` and passed to `curl` on stdin, so it never shows up in a process list. The helper never refreshes the token, because that would sign Claude Code out. When the session expires it asks you to open Claude Code.
- Limits are cached for 60 s, so several bars share one request.
- Transcripts (`~/.claude/projects/**/*.jsonl`) are append-only. An index in `~/.cache/dms-claude-usage` remembers how far each file was read, so a refresh reads only new lines: about 40 ms with 1 GB of transcripts. Responses copied into resumed sessions are counted once.

## Install

```sh
git clone https://github.com/Matnazar-Matnazarov/dms-claude-usage ~/projects/dms-claude-usage
~/projects/dms-claude-usage/install.sh
```

Needs Rust (cargo) and `curl`. Then add **Claude Usage** to a bar in **Settings → Widgets**. Sign in to Claude Code once so the credentials file exists.

## Privacy

Nothing leaves your machine except the one request Claude Code's own `/usage` makes. Token counts and costs are computed locally from your transcripts.

MIT © Matnazar Matnazarov
