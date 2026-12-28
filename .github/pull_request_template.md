Closes #

## What

<!-- One paragraph: what this PR does and which task card it implements. -->

## Tests

<!-- The new tests, what you tried by hand, and what you could not try. -->

## Checklist (AGENTS.md §8)

- [ ] Every acceptance criterion of the card is met (tick them on the issue too)
- [ ] Stayed inside the card's Scope
- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo nextest run --workspace` and `cargo test --workspace --doc`
- [ ] `cargo deny check` and `python3 -I scripts/check_docs.py`
- [ ] No `unwrap`/`expect`/`panic!`/`todo!` outside tests; no new dependency without a reason below
- [ ] Manual checks the card asks for are described below

## Notes for the reviewer
