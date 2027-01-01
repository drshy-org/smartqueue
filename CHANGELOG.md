# Changes

## 0.1.0

The first version. What it does:

- a queue for heavy jobs on one Mac: a job starts when its memory is there, and
  waits if not
- shares for whatever else is limited: the GPU, and up to eight of your own
- levels, folders with a level of their own, and turns between projects
- if memory runs out, one job that may be stopped is stopped and run again later
- jobs survive the scheduler: it can crash or be updated while they run
- `submit`, `wait`, `status`, `list`, `logs`, `cancel`, `retry`, `level`, `machine`
  and `settings`, each with `--json`
- the same over MCP, for agents and other programs
- `setup` and `uninstall`, without administrator rights
