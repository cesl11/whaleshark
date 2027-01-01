# Third-party skills

Both are MIT licensed. The license texts are in this folder.

| Skills | Source | Commit |
| --- | --- | --- |
| `ponytail` | https://github.com/DietrichGebert/ponytail (`skills/ponytail`) | c01848810e995f356b91dfcf5d1d24fa8c5dda67 |
| All others, `../agents` and `../docs` | https://github.com/cursor/plugins (`harness/pstack/claude-code`, pstack 0.15.51) | 6806285baa693aa11896f68bdb1b9d12d54ff779 |

Changes to pstack:

- Left out the guide images and the `statechart` test suite.
- Changed names and paths in `docs/harness/claude-code.md` and `agents/poteto-agent.md` because the skills are installed as project skills, not as a plugin. Commands are `/unslop`, not `/pstack:unslop`.
- Removed the Cursor model name from `agents/poteto-agent.md`.
- Linked `poteto-help` to the pstack README online.
