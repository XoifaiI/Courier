# Courier for VS Code

Language support for [Courier](https://github.com/xoifaii/Courier) schemas, the `.courier` files
the Courier compiler turns into bit packed, strictly typed Roblox networking.

## Features

- **Sizes as you type.** Every field shows the bits it costs, and every event shows the size of
  one message, with the most it can take in bytes when that has a bound.
- **Every error at once**, in the file it is in, across every schema of the folder. A
  declaration that is fine keeps its sizes and hover while another is broken.
- **Quick fixes** for mistakes with one obvious fix: a misspelt type or attribute, a second `?`,
  misplaced or conflicting attributes (`@delta`, `@sync`, `@batch`, `@deep`, `@view`, `@aligned`,
  `@utf8`, `@finite`), a width past 32, a range written backwards.
- **Warnings** for an unreliable event whose message can outgrow the 900 bytes an unreliable
  stream holds by default.
- **Hover** explains every built-in type (`vec2`, `vector`, `cframe`, `unit`, etc.), keyword and
  attribute, and shows how each event (including wire-level `@batch`), type, field, enum value and
  union variant is sent.
- **One folder, one schema.** Types declared in one file work in the others, so hover, go to
  definition, find references and completion all follow them.
- **Rename** an enum, struct, union, event, function, field, enum value or union variant
  everywhere it is used. A rename that would break the schema is refused.
- **Completion** that fits where you are: declarations, `from`, `Server` or `Client`,
  `unreliable`, every type after a `:`, any width from `u1` to `u32`, a type's arguments inside
  its parentheses (including `vector(` and `vec2(`), Roblox classes inside `Instance(`, and `?`,
  `[..N]` or context-filtered attributes (`@sorted`, `@distinct`, `@soa`, `@deep`, `@view`,
  `@aligned`, `@utf8`, `@finite`, `@delta`, `@sync`, `@batch`, `@hot`, `@cold`, `@weight`).
  Signature help shows what a type's arguments are.
- **Outline, breadcrumbs and folding** for each declaration and its fields, values and variants,
  a search across every schema in the workspace, and colours that tell a struct from an enum.
- **Compile on save.** Saving a schema compiles its folder into the module Rojo syncs, so you
  do not need `courier watch` running. It keeps the runtime the module was built with
  (`--runtime`). A project built with `--serializer`, or into a folder other than its schemas',
  should turn `courier.compileOnSave` off and build as it does now.

## Requirements

The extension runs the `courier` compiler. Install it with [Rokit](https://github.com/rojo-rbx/rokit):

```sh
rokit add xoifaii/Courier
```

The compiler carries this extension too: `courier vscode` installs it into VS Code, Cursor and
Windsurf.

## Settings

| Setting | Default | What it does |
|---|---|---|
| `courier.path` | `courier` | The compiler to run, a name on PATH or a full path |
| `courier.compileOnSave` | `true` | Compile a schema's folder whenever a schema in it is saved |

Inline sizes are VS Code inlay hints. Turn them off with `editor.inlayHints.enabled`.

In an untrusted workspace the extension runs only the compiler named in your user settings,
never one a workspace's settings name.
