<!--
Say what the change does and why, in prose, in as few sentences as it
needs. Link the issue it closes.
-->

- [ ] CI is green on the final head (it is the gate for a pull request)
- [ ] Socket wire changes run `just conformance-record-socket`, regenerate the contract record under `crates/forge-test-harness/baselines/socket/`, read the diff against the client and `socket_replay` passes
- [ ] UI changes are reflected in the book's `docs/book/src/ui/` pages
- [ ] Anything this change makes false in `docs/book/` (published on merge), `README.md`, `CONTRIBUTING.md` or `CLAUDE.md` is updated here, not later
