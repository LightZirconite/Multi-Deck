# Review, delivery and installation

User authorization (2026-09-06): review/improve the project, commit all scoped
changes, push to origin, install and run Linux. Preserve existing configuration.

1. **Done:** review persistence, IPC/KWin, lifecycle, deployment, diagnostics and Windows
   safety entrypoints. Current live config: scaling off, output apply disabled,
   configured dense reference, setup complete. No running agent found.
2. **Done:** improve compositor read-back verification, restore transaction locking,
   live topology detection and installed script refresh; clarify status.
3. **Done:** run isolated checks and release build; inspect full staged diff and secrets.
4. **In progress:** commit and push main to the verified origin, then install and start Linux.
5. Verify installed binary, autostart, D-Bus, loaded script and journal. Test
   a disposable window round trip if feasible; record exact limitations.

No synthetic keyboard input or unrelated application-window changes in tests.
No changes to the user's compositor scaling configuration are planned.
