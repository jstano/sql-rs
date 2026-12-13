Read AGENTS.md and REVIEW.md. REVIEW.md is the improvement plan for sql-rs: unchecked items are the remaining work, grouped in priority order. Bugs 1–9 are already fixed (commit 1d47863), and AGENTS.md records why each fix is built the way it is. Don't undo those designs.

Start with section 2, "Follow-ups from the fixes", then go on to section 3. For each item:
- implement it with tests;
- keep `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` clean;
- run the Docker tests that apply: PostgreSQL with `DOCKER_HOST=unix://$HOME/.colima/default/docker.sock RUN_DOCKER_TESTS=1`, and SQL Server under Rosetta as in AGENTS.md's Testing section; always stop the sqlrs-test colima profile afterwards;
- tick its checkbox in REVIEW.md;
- update AGENTS.md if the design changes.

Use Sonnet subagents for the implementation, run in parallel where the items touch separate files. Don't use the agent worktree isolation option: it picks the wrong repo here. Create detached worktrees by hand under .claude/worktrees/ inside sql-rs and give each agent its absolute path. Merge their work back yourself and run the full checks on the merged tree.

Don't commit or push until I ask. When a batch is done, summarize what changed, which tests ran with their results, and anything not verified.
