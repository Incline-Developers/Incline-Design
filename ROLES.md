# Roles

Who decides what in Incline, who leads which area, and how lanes work.
The maintainers can change any of it.

## Who decides

- **Owner.** Leo owns the project and has the final word.
- **Maintainers.** Leo and Lucas merge and release.
- **Area leads.** Approve specs and review PRs in their area. People put
  themselves forward and the maintainers confirm.
- **Contributors.** Build approved specs.
- **Anyone** can ask for something. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Areas and lanes

An area is one of the app's workspaces. Each area can have a lane: a
long-lived branch, named after the workspace, for work only that
profession uses.

| Lane            | Covers                                                          |
| --------------- | --------------------------------------------------------------- |
| production      | mine design, polylines and polygons, Booleans, pit optimisation |
| drill-and-blast | patterns, charging, blasts                                      |
| geology         | drillholes, strata, geological surfaces and models              |
| survey          | coordinate systems, point clouds, pickups, measured surfaces    |
| planning        | scheduling, solids                                              |

How a lane works:

- A lane opens only when someone leads it. Until then that area's work
  goes to staging. A maintainer creates the branch.
- PRs into a lane are reviewed by its lead. The maintainers may also let
  a lead merge into their own lane.
- The lead keeps the lane current by merging staging into it.
- When the lane's work is ready for everyone, it goes into staging by a
  PR, merged by a maintainer, and never any other way.

Only geology is open today. The others open when someone leads them.

Where a PR goes: anything every user wants goes to staging. Work only one
profession uses goes to its lane. Nothing goes to main.

## Who leads what

What each person has built so far, from the git history. Each person
fills in the last column for themselves, or leaves it blank. If their
row is on staging, a maintainer has merged it and they lead that area.
Anyone not listed may add a row, in its own small PR.

| Person | GitHub          | Built so far                                                          | Wants to lead                     |
| ------ | --------------- | --------------------------------------------------------------------- | --------------------------------- |
| Leo    | leotimmins1974  | core, UI, renderer, Mineflow (#17), MCP and Bench Design (#129)       |                                   |
| Lucas  | trimental       | Planning workspace with HiGHS and SCIP (#68), scheduling (#125)       |                                   |
| Denis  | denismikulich91 | pit optimisation (#79, #86), NPV scheduling (#118), translations (#7) |                                   |
| Norman | normanheckscher | geology: #57 to #135, the geology manual                              | geology, with merge into its lane |
| Jon    | jongane         | Booleans proposal (#140)                                              |                                   |

A lead steps down or changes area by editing their row, with the
maintainers agreeing.

## Changing this file

The maintainers may amend any of it at any time. Anyone else's change
goes in its own small PR, approved by a maintainer.
