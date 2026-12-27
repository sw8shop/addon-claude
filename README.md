# Claude Code for sw8shop

Runs Claude Code as an agent of sw8shop, with its chat, its questions and its conversations, and plans new projects
with it. It uses the Claude Code that you have installed, with your own login.

It is an official addon of [sw8shop](https://github.com/sw8shop/sw8shop), which runs a team of AI agents in a project folder, and it belongs to that project.
[Its page in the docs](https://sw8shop.com/docs/addons/claude-code/) says how to use it.

## Build and test

You need a Mac with Apple silicon or Windows on x64, and Rust.

```sh
cargo build
cargo test
```

The tests in `tests/` run on a Mac against a stand-in for Claude Code, so they need no account.

To make the package that sw8shop installs, clone sw8shop with `--recurse-submodules`. This repository is its submodule
`addons/claude`, and "Build from source" in the README there says how to pack one addon.

[`package/`](package/) holds the manifest, [`src/`](src/) the program. [`notes/prompts/`](notes/prompts/) holds the built-in prompts.

## Licence

[MITNC-1.0](LICENSE), also called MIT + NO CLAUDE
