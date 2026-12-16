# Disk Space & Cache Cleanup

- Archiving a Claude session doesn't delete its worktree: the app keeps it ready for reuse,
  `target` and all. Don't tell the maintainer archiving frees space.
- Keep `C:\projetos\OpenExplorer-build\codigo`: `executar-tudo.ps1` builds from that worktree.
- **mbx cache** (run outside the main checkout): `mbx cache remove <path>` for each line of
  `mbx cache projects`, then `mbx gc --max-size 0`. Every worktree's next build starts cold.
  Measure first (`mbx gc --dry-run`); a folder that won't go (`Access denied`) is an exe still
  running.
- **WSL**: each worktree tested there keeps about 5 GB in `~/oe-wsl/<worktree>`. Deleting one
  (`rm -rf ~/oe-wsl/<worktree>`) frees space inside the distro only;
  `wsl -d archlinux -u root fstrim -v /` then gives it back to `C:` (the distro's disk file is
  sparse), with nothing to shut down. Leave one folder: with none, the next test builds cold
  (about 7 minutes).
- **Cargo's copies of Rune** (`~\.cargo\git\checkouts\rune-*\<commit>`, about 0.3 GB for each
  commit ever pinned) are never removed by Cargo: delete the ones no worktree's `Cargo.lock`
  names; Cargo makes a missing one again.
