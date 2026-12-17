# Specs

This folder holds the specs of what has been built. Each one arrives in
the PR that builds it.

A spec starts as an issue filed with the Spec form (see
[CONTRIBUTING.md](../../CONTRIBUTING.md)). It says in plain words what a
feature does, who needs it, what goes in and comes out, why, where any
maths comes from, and how we'd know it works.

A maintainer or the lead for its area approves a spec by adding a label.
Build a spec only once its issue has the `approved` label. Until it is
built, the issue is the spec. Whoever builds it adds it here in the same
PR:

- one spec per file, named for its topic in kebab-case, for example
  `slope-colours.md`
- the issue's sections as headings, in the form's order
- a first line linking the issue and naming who approved it

Whoever merges the PR closes the issue; GitHub does it by itself only for
PRs into main. Closed as completed means built; closed as not planned
means turned down.

Once a spec is built, its file stays as the record of what was asked for,
and is not edited. If the code has changed since, leave both alone and
say so. A later change gets its own spec.

Most of Incline was built before this folder existed, so most features
have no spec here. The code is their record. Changing one starts with a
Spec or Bug issue, like anything else.
