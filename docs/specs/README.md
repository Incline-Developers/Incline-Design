# Specs

This folder holds approved specs. Only approved specs get built, and each
PR that builds one links it.

A spec starts as an issue filed with the Spec form (see
[CONTRIBUTING.md](../../CONTRIBUTING.md)). It says in plain words what a
feature does, who needs it, what goes in and comes out, why, where any
maths comes from, and how we'd know it works.

A spec is approved when a maintainer or the lead for its area says so in
the issue. The approver, or someone they ask, then copies it here:

- one spec per file, named for its topic in kebab-case, for example
  `slope-colours.md`
- the issue's sections as headings, in the form's order
- a first line linking the issue and naming who approved it

A spec changes in a PR, like code, approved the same way. Once a spec is
built, its file stays as the record of what was asked for.

Most of Incline was built before this folder existed. A feature with no
spec here is not free to change: the code is its record.
