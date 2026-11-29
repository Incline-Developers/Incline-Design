# Surfaces in Incline Design

Written for Incline Design **v0.4.0-dev**.

This page covers making the reference surface of a seam in the Geology workspace: one point per hole, then a surface through those points and any control polylines you drew. It is for geologists and students doing the work by hand.

## Contents

1. [Concepts](#1-concepts)
2. [Reference Points](#2-reference-points)
3. [Build Surface](#3-build-surface)
4. [Rings after a Build Surface refusal](#4-rings-after-a-build-surface-refusal)
5. [Modelling settings](#5-modelling-settings)

---

## 1. Concepts

Where this fits: these tools serve steps 1 to 3 of [Modelling](../README.md#modelling), in the Publish Model stage of the geologist's life cycle. The reference surface is the base the published seam model is built on. Next in the flow: [Sections](../sections/README.md).

A seam has a roof (its top) and a floor (its base). Each drill hole that cuts the seam gives one point on the roof and one on the floor, at the height the log gives. The reference surface is the first of the two built, the better-defined, usually the roof: a smooth surface through its points and the polylines. The other surface comes from the seam's thickness, on [Seam Thickness](../thickness/README.md).

Points alone leave gaps between the holes. Polylines interpolate the surface between the holes: a control polyline is an open polyline drawn where you know, or have decided, where the surface runs, and every vertex carries a height. The surface runs through the polyline at the polyline's own heights. A pick is the stronger evidence: it was measured from the hole's log and downhole geophysics, where most polylines are interpreted. Where a polyline and a pick sit at the same place in plan, **Build Surface** uses the polyline's height and, where the two differ by more than 0.05 m, reports the pick it overrode and by how much, so check every override against the hole: a polyline should only win where an observation stands behind it.

A closed polyline is the extent: the deposit, or the area being mined, and the finished surface is cut to it. Keep the control polylines of one surface on one layer. The extent is the one closed polyline you select with the points, and **Build Surface** shows it on its own **Extent** line. Points outside the extent still shape the surface, so distant holes keep carrying the trend.

**Build Surface** is an exact interpolator, a thin plate spline read on a square grid in plan, a height every 5 m unless you choose another spacing: it passes exactly through what it keeps. Between them it bends as little as it can, on a plane that carries the trend, so through three points and nothing else it is the flat plane through them. So the surface is only as good as the points and polylines, and the build reports what it cleaned, left out and overrode, for you to judge. It joins small disagreements where polylines cross in its own copy, and rings on the polylines what it left out or refused.

Drawing the control polyline and the extent uses **Create Polyline** and the vertex tools. **Clean Polylines** fixes small disagreements in the polylines themselves and rings the rest for you to fix by hand; it is on its own page, [Clean Polylines](../control-polylines/README.md#2-clean-polylines).

Where this page says the console, it means the activity console. It is closed at first; **View > Show Console** shows and hides it and remembers your choice. A warning or an error also opens an alert with its words.

## 2. Reference Points

### What it does
Places one point per selected hole on the roof or floor of a seam, as a new layer of points.
### Why a geologist uses it
The hole logs say where the seam is down the hole; the surface needs where it is in space. The point is the first pick you can look at, move your eye along and question, before any surface exists.
### Where it is
Geology workspace > **Modelling > Reference Points...**
### Before you start
Drill holes are loaded, with the seam logged in a categorical field. The entry is always enabled. Selecting the holes you want points on first, either the whole drill hole dataset or single holes, prefills the dialog; **Pick** can also set them. The seam you chose last time in this session is remembered.
### Steps
1. Select the holes and open **Modelling > Reference Points...** The dialog is titled **Reference Points**. Its **Holes** line counts the holes and names their dataset, for example "3 holes from 'collars + 1 files'", or gives the number of datasets when the holes come from more than one.
2. Leave **Points at** on **A logged pick**.
3. Under **Working section field** choose the field that carries the seam code. Under **Working section** choose the seam: a named working section, made as in [Working Sections](../drill-holes/README.md#4-working-sections) and listed first with "(working section)" after its name, or a single code. The console names a working section the same way. Under **Side** choose **Roof** or **Floor**.
4. Press **Make**. A new layer appears, named after the seam and the side, for example `A Roof Points`, with one point per hole at the height of the seam's roof or floor in that hole. A working section and a code of the same name give the same layer name, and a name already taken gets a number, for example `A Roof Points (2)`. The new points are left selected, ready for **Build Surface**.
5. For a ground surface, open the dialog again, set **Points at** to **The collars** and press **Make**: a layer `Collars` gets one point per hole at its collar, and those points are left selected.

![Geology workspace, plan view: the Reference Points dialog open over S1 to S3, Working section A, Side Roof, Make button visible](images/01-reference-points-dialog.svg)

![Geology workspace, plan view: three points of the layer A Roof Points selected at S1, S2 and S3, console showing the placed-holes line](images/02-reference-points-result.svg)
### Options and defaults
| Option | Default | What it does |
|---|---|---|
| **Holes** | The holes selected when the dialog opened | A count plus **Pick**, which opens the **Pick from View** prompt to choose others. |
| **Points at** | **A logged pick** | Or **The collars**, one point per hole at its collar. |
| **Working section field** | The first categorical field | The field that carries the seam or working section. |
| **Working section** | The first section the holes log, else the first code | A named working section, or one code. |
| **Side** | **Roof** | **Roof** is the top of the seam, **Floor** its base. |

### What it refuses and why
- The entry is always enabled. With no hole selected the **Holes** row reads "No holes selected"; **Pick** fills it.
- **Make** greyed: no holes to place points on, as after **Pick** then **Clear** or when their set is closed: "Pick the holes to place points on".
- **Make** greyed: no working section is chosen, as when the holes have no categorical field ("No categorical field") or the field holds no values ("No values").
- Warning alert "No hole holds", the chosen seam, "in that field", for example "No hole holds 'A' in that field": none of the holes logs that value; nothing is made.
- Warning, for example "1 holes log 'A' where their trace does not reach, and are left out of the reference points": a hole logs the seam above where its trace starts or below its last station, so it has no place for a point. When every hole holding the seam is like that, this warning comes alone, without "No hole holds".
- A hole that logs the seam twice gives its upper run and is named, for example "Uppermost run used, flagged: H2". Two or more datasets whose working sections of one name differ: "Working section", the name, "is not the same in every selected dataset; each dataset's own was used." Each is a warning: an alert titled **Build Reference Points** opens, listing every line of the run.
- The result line, in the console under **Build Reference Points**, reads, for example, "Reference points: 3 holes placed, 0 without 'A', 0 flagged as possible fault repeats". For **The collars** it reads "Collar points:", then the holes placed and the holes without a collar; with no collar to place, the warning is "None of the holes has a collar to place a point at".
### Related tools
[Build Surface](#3-build-surface), [Import drill holes](../drill-holes/README.md#2-import-drill-holes), [Thickness Points](../thickness/README.md#2-thickness-points).

## 3. Build Surface

### What it does
Grids the selected points, and any selected control polylines, into a new surface with a thin plate spline, read on a square grid in plan, 5 m apart unless you choose another spacing, passing exactly through what it keeps.
### Why a geologist uses it
It turns picks into a surface you can cut, measure thickness against and check. Control polylines interpolate the surface between the holes where you know more than the holes say; the extent says where the surface should stop.
### Where it is
Geology workspace > **Modelling > Build Surface...**
### Before you start
A project is open. The entry is always enabled. Selecting the points and, if you want them, the control polylines (open polylines) and one extent (a closed polyline) first prefills the dialog; the **Points** row's **Pick** can also set all three, told apart by kind. The points and the vertices of the control polylines must number at least 3, or **Make** stays grey.
### Steps
1. Open **Modelling > Build Surface...** The dialog **Build Surface** shows what it builds from. **Points** gives the count and the layer, for example "3 point(s) on 'Roof points'". **Controls** gives the open polylines, for example "1 control polyline(s) on 'Roof controls'", or "No control polylines". **Extent** reads "No extent" when no closed polyline is selected. Under them is **Grid spacing**.
2. Check **Output name**. For points made by **Reference Points** in this session it offers the seam's roof or floor name, for example `A Roof`; otherwise the name of the points' layer when they sit on one layer, else `Surface`. Type another name if you want one.
3. Press **Make**. A progress line "Building surface…" runs, then a new surface appears.
4. Read the result in the console, on the row **Build Surface**. Its last line is "Created triangulation", with the surface's name and counts. The run record reads "Run record:", then the points used, the picks given, the picks merged and the picks left out under control polylines, then the method, the spacing, who built it and when. With no extent the console notes "No mask selected; the surface is clipped to the points' outline plus 25 m". When the run warns, an alert titled **Build Surface** opens as it ends, listing every line of the run in order.
5. To clip, draw a closed polyline round the holes, select it with the points and build again: each build adds a surface, nothing is replaced.

A pick that lies on a control polyline in plan, within 1 cm of it, is left out and the polyline's height is used there. Where the two heights differ by more than 0.05 m the run warns and gives both, for example "Control polyline overrides the pick at (1000.000, 1000.000): pick 80.00 m, control 79.50 m, difference -0.50 m", the difference being the polyline's height less the pick's. Within 0.05 m the pick is left out without a warning.

![Geology workspace, plan view: Build Surface dialog open with Points, Controls, Extent and Grid spacing lines and the Make button](images/03-build-surface-dialog.svg)

![Geology workspace, 3D view: the new surface A Roof with the control polyline lying on it, and the three roof points](images/04-build-surface-result.svg)
### Options and defaults
| Option | Default | What it does |
|---|---|---|
| **Points** | The points selected at open | A count plus **Pick**, which reads points, control polylines and extent again from the new selection. |
| **Controls** | The open polylines selected at open | Shown only; set by the **Points** row's **Pick**. The surface runs through them at their own heights. |
| **Extent** | The one closed polyline selected, else none | Shown only; set by the **Points** row's **Pick**. The surface is cut to it. Without one: the points' outline plus 25 m. |
| **Grid spacing** | 5 m | The distance between grid nodes along X and Y: 0.5, 1, 2, 2.5, 5, 10, 20, 25 or 50 m. The spline is the same at every spacing; a finer grid reads it at more places. |
| **Output name** | The seam's roof or floor name for reference points made this session, else the name of the points' one layer, else `Surface` | Name of the new surface. |

### What it refuses and why
- The entry is always enabled. Hover a greyed **Make** for the reason.
- Too few points, for example "2 point(s) selected; a surface needs at least 3", or with polylines "1 point(s) and 1 control polyline vertex(es) selected; a surface needs at least 3 between them".
- More than one closed polyline selected: "Select exactly one closed polyline to clip the surface to".
- Too many grid nodes: **Make** stays greyed and its hover reads "About", the node count, "grid nodes in the box around the extent, over the budget of 4000000", then the finest spacing that fits.
- Extent: "The extent polyline crosses itself in plan"; "No part of the surface falls inside the extent"; "1 point(s) inside the extent; a surface needs at least 3".
- "Open a project before building a surface" with no project.
- Polylines: the build cleans its own copy (**Clean Polylines**, **Join all at halfway**; the polylines in your project are unchanged) and says what it changed. A polyline that clashes is left out by name, for example "Polyline 2 left out: it runs along polyline 1 at (1100.000, 1000.000)". Too many points: "The control polylines do not fit the budget of 4000 points for one surface"; nothing is built. Refusals ring the places, see [section 4](#4-rings-after-a-build-surface-refusal).
- Error alert "Build Surface failed: ..." carries any other reason.
- No output name: **Make** stays greyed and its hover says so.
- Steep pairs, for example "1 pair(s) of points closer than 5 m in plan are steeper than 80 degrees", is a warning only, in the **Build Surface** alert; the surface is built.
### Related tools
[Reference Points](#2-reference-points), [Modelling settings](#5-modelling-settings), [Clean Polylines](../control-polylines/README.md#2-clean-polylines), [Thickness Points](../thickness/README.md#2-thickness-points).

## 4. Rings after a Build Surface refusal

### What it does
Marks, on the canvas, each place in the control polylines that stopped **Build Surface** or got a polyline left out, and gives you the repair on a right click.
### Why a geologist uses it
A refusal that says "somewhere" is no use. The ring puts the problem under the cursor, so you repair it by hand and build again.
### Where it is
Geology workspace, plan or 3D view. Rings are drawn on the canvas only. Right-click a ring for its repair rows; the ring menu and its rules are described once, under [Rings and the ring menu](../control-polylines/README.md#rings-and-the-ring-menu) in **Clean Polylines**. The view toolbar button **Unhide All** shows hidden polylines again.
### Before you start
A **Build Surface** that refused, or that built with polylines left out. **Clean Polylines** rings places too, with the same ring menu.
### Steps
1. After a refusal an error alert titled **Build Surface** opens and lists the polylines, as the console does, for example "2 refused control polyline(s) are now selected", and "The other 1 control polyline(s) are hidden; Unhide All on the view toolbar brings them back". The view frames the refused polylines and each bad place is ringed.
2. Right-click a ring and repair the place from the ring menu: read the ringed vertex in the table and delete it if it is wrong, or edit the polyline there by hand. The build has already joined, in its own copy, every crossing that missed by 5 m or less, so a ring from a build offers **Join here at halfway** only where the polylines as drawn, all on one layer, still meet within 5 m.
3. Click **Unhide All** on the view toolbar; the console says "Showed", the count, "hidden object(s) again".
4. Start the next build: it clears the old rings itself.
5. When a build succeeds with polylines left out, those polylines stay selected and ringed beside the new surface, nothing is hidden, and a **Build Surface** alert lists them, for example "1 control polyline(s) left out of this build, each ringed and selected; the surface is built from the rest:".

![Geology workspace, plan view: two control polylines, one ringed at the refused crossing, the ring menu open on Delete vertex 3 of polyline 1, Show vertex 3 of polyline 1 in the table, and the same two rows for polyline 2](images/05-rings-ring-menu.svg)
### Options and defaults
| Option | Default | What it does |
|---|---|---|
| **Rings** | Drawn at every refused place | How long they stay: see [Rings and the ring menu](../control-polylines/README.md#rings-and-the-ring-menu). |
| **Other polylines** | Hidden after a refusal | Hidden in one undo step; **Unhide All** brings them back, as does one undo, which also clears every ring. |

### What it refuses and why
- A ring offers only the rows its polylines allow, hidden and locked polylines included: see [Rings and the ring menu](../control-polylines/README.md#rings-and-the-ring-menu).
### Related tools
[Build Surface](#3-build-surface), [Clean Polylines](../control-polylines/README.md#2-clean-polylines).

## 5. Modelling settings

### What it does
Holds the project settings **Build Surface** reads: when to warn of steep pairs of points. The same dialog holds the **Model envelope**, with **Add**, **Apply** and **Remove**.
### Why a geologist uses it
Two picks close together and far apart in height make a grid ripple. The warning names them so you can ask whether the picks are right; it never refuses or repairs.
### Where it is
Geology workspace > **Modelling > Modelling Settings...** The dialog **Modelling Settings** has two sections, **Build Surface** (the steep-pair rows) and **Model envelope**. Saved with the project.
### Before you start
Open a project.
### Steps
1. Open **Modelling > Modelling Settings...** and find the **Build Surface** section.
2. Set **Steep-pair distance** and **Steep-pair angle**, for example 3 m and 70 degrees. Each change is sent when you finish typing or dragging.
3. The console reports "Modelling settings set." and the settings line.
4. **Build Surface** uses the new values at its next build; its dialog no longer shows the settings.

![Modelling Settings dialog, Build Surface section, Steep-pair distance 3 m and Steep-pair angle 70 degrees](images/06-modelling-settings-tab.svg)
### Options and defaults
| Option | Default | What it does |
|---|---|---|
| **Steep-pair distance** | 5 m | Pairs of points closer than this in plan are examined. |
| **Steep-pair angle** | 80 degrees | Pairs steeper than this are named when a build succeeds. |
| **Model envelope** | None | Hover **Add** to see what happens with no envelope; hover **Apply** when it is grey to see why. The one note left says where **Apply** will snap the edges. |

### What it refuses and why
- Distance must be at least 0.01 m, the least the summary shows as more than 0: "The steep-pair distance must be a number of metres, at least 0.01".
- Angle must be above 0 and at most 90: "The steep-pair angle must be more than 0 and at most 90 degrees".
- The two fields hold their values inside these limits, so an invalid set is never sent; a project saved with one opens with every modelling setting at its default and the warning "Project modelling settings could not be read; the defaults are used".
### Related tools
[Build Surface](#3-build-surface).
