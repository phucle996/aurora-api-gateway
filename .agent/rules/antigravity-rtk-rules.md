---
trigger: model_decision
---

# RTK - Rust Token Killer (Google Antigravity)

**Usage**: Token-optimized CLI proxy for shell commands.

## Rule

Always prefix shell commands with `rtk` to minimize token consumption when supported (`git`, `cargo`, `ls`, `grep`, `find`, `docker`, `gh`).

Examples:

```bash
rtk git status
rtk cargo test
rtk ls crates/
rtk grep "pattern" crates/
rtk find "*.rs" .
```

## Meta Commands

```bash
rtk gain              # Show token savings
rtk gain --history    # Command history with savings
rtk discover          # Find missed RTK opportunities
rtk proxy <cmd>       # Run raw (no filtering, for debugging)
```
