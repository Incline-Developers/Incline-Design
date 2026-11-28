# Control Polylines in Incline Design

Written for Incline Design **v0.4.0-dev**.

This page covers what a control polyline is, drawing polylines, cleaning them and draping them on a surface: the polylines that interpolate a seam surface between the drill holes. It is for geologists and students who build the surface by hand.

## Contents

1. [Concepts](#1-concepts)
2. [Clean Polylines](#2-clean-polylines)
3. [Remove Last Vertex](#3-remove-last-vertex)
4. [Next Vertex](#4-next-vertex)
5. [Copy Along a Polyline](#5-copy-along-a-polyline)
6. [Carry On a Polyline](#6-carry-on-a-polyline)
7. [Redraw Between Vertices](#7-redraw-between-vertices)
8. [Reverse Polyline Direction](#8-reverse-polyline-direction)
9. [Drape Following Triangles](#9-drape-following-triangles)

---

## 1. Concepts

Where this fits: these tools serve [Modelling](../README.md#modelling), in the Publish Model stage of the geologist's life cycle: its step 2, polylines that interpolate the surface between the holes, and the cleaning of step 3. The polylines are drawn and cleaned before the first surface is built, and they carry the geologist's interpretation into the published model. Next in the flow: [Polyline Vertices](../polyline-vertices/README.md).

Why draw polylines at all? Before computers, a geologist drew cross sections by hand, in coloured pen on paper, from a road cutting, a hillside or a highwall. Those drawings were how geology was conveyed: what the ground is doing, and how it came to be that way. A control polyline is that drawing, made on the computer. Each polyline is a line of your interpretation, and a set of them, section by section, turns scattered holes into a model of the ground in three dimensions. A section is two dimensions, so anyone who can read one can draw what they see on it, and the sections together make the model. The drawing is done with CAD tools, so this page and the next teach a little CAD: only as much as drawing a section needs.

A control polyline is an open line you draw where you know, or have decided, where a seam surface runs: along a roof you traced from the holes, along a subcrop, along a fault trace. The surface you build later passes through the polylines, so the polylines interpolate it between the holes. A polyline has a height on every vertex. A pick at a hole is the stronger evidence: it was measured from the hole's log and downhole geophysics, where most polylines are interpreted. Where a polyline and a pick sit at the same place in plan, **Build Surface** uses the polyline's height and reports the pick it overrode and by how much, so check every override against the hole: a polyline should only win where an observation stands behind it. Two polylines that cross in plan should agree in height where they cross, as the surface cannot be at two heights at one place.

Polylines of one layer are used together, so keep the polylines of one surface on one layer, and one surface per layer. A closed polyline is the extent: the deposit, or the area being mined. **Build Surface** takes at most one, selected with the points, and shows it on its own **Extent** line.

The Geology workspace has a menu called **Geology Design**. It groups the polyline tools by what each does to a polyline, in five submenus:

- **Draw**: make a polyline and keep drawing it.
- **Edit**: change a whole polyline.
- **Join and Split**: cut polylines where they meet, or break one apart.
- **Vertices**: work on single vertices and the spacing between them.
- **Surface**: lay a polyline on a surface.

**Draw**, **Edit** and **Surface** are on this page. **Join and Split** and **Vertices** are on [Polyline Vertices](../polyline-vertices/README.md).

The polyline tools below are in the Geology workspace only, except **Clean Polylines**, which the **Design** menu of the Production workspace also carries. The plain drawing tools are in the same menu and are not described here: **Create Point**, **Create Line**, **Create Polyline**, **Create Circle**, **Create Text**, **Move Design**, **Set X...**, **Set Y...**, **Set Z...**, **Offset**, **Trim/Extend Line**, **Bezier Polyline**, **Chamfer Polyline Corners**, **Join Polylines**, **Split Polyline At Points**, **Explode Polyline to Lines**, **Delete Points**, **Insert Points at Crossings**, **Insert Points at Elevation...**, **Drape to Topography**, **Create Triangulation**, **Strike and Dip**, and **Measure Distance**. Only the segment readout **Measure Distance** shows in Geology has a section, on [Polyline Vertices](../polyline-vertices/README.md#14-measure-distance-segment-readout).

Tools that work in the plane of a section are on the [sections page](../sections/README.md).

Tools that work on whole polylines take the selected polylines. They are always enabled; with nothing suitable selected, **Clean Polylines** and **Reverse Polyline Direction** open a **Pick from View** prompt instead.

Where this page says the console, it means the activity console. It is closed at first; **View > Show Console** shows and hides it and remembers your choice. A warning or an error also opens an alert with its words.

---

## 2. Clean Polylines
### What it does
Fixes the small flaws and disagreements in the selected open polylines themselves, and rings the rest for you to fix by hand.
### Why a geologist uses it
A polyline drawn by hand picks up small flaws: a point clicked twice, a spike, a stretch that doubles back, two polylines that meet a few centimetres apart in height. **Build Surface** cleans these in its own copy at each build and leaves the polylines as drawn. **Clean Polylines** does the plain tidying in the polylines themselves in one step and names every place it did not dare to change, so your judgement goes to the places that need it, such as two polylines that miss each other by metres.
### Where it is
- Geology workspace: **Geology Design > Edit > Clean Polylines**.
- Production workspace: **Design > Clean Polylines**.
- Right click anywhere on the canvas while open polylines are selected: **Clean Polylines**.
### Before you start
Select one or more open polylines (closed lines are not taken); they are cleaned at once. The entry is always enabled. With no open polyline selected it opens the **Pick from View** prompt "Select the open polylines to clean."; **Done** stays disabled until at least one is picked, then the tool runs. A project must be open. Each layer is cleaned on its own, so polylines are never compared with another layer's. Polylines that are hidden or locked are left out, as **Reverse Polyline Direction** leaves them: the console logs "2 selected polyline(s) left out: hidden or locked" before the run. Polylines are numbered from 1 among the selected polylines of each layer, in the order they were made, and the console uses those numbers. A polyline left as drawn keeps its place in the numbering, so the polylines cleaned may read 1, 2 and 4. **Clean this polyline** on a ring cleans one polyline and keeps the number the ring's run gave it; a new **Clean Polylines** run numbers afresh from 1.
### Steps
1. Select the open polylines to clean. They may be on more than one layer.
2. Choose **Geology Design > Edit > Clean Polylines**.
3. Open the console and click the **Clean Polylines** row to read its lines. The run starts with "Cleaning polylines:" and the count of polylines and layers it took. Each layer with a change has a line "Layer" with its name and count of polylines, then one line for each change. Polylines that cross in plan and miss each other by 0.5 m or less in height there are joined at the halfway height, for example:
   - "Layer Roof: 3 polyline(s)"
   - "Polylines 1 and 2: joined at the halfway height 78.20 at (1100.000, 1100.000), they missed by 0.40 m"
4. Where crossing polylines miss by more than 0.5 m, a shared vertex goes into each, the heights stay as they are, and a ring is drawn at the place. The console says, for example, "Polylines 1 and 3: shared vertex put in at (1050.000, 1100.000), they miss by 3.00 m".
5. Read what is left for you. When anything is, the run warns, with each layer line again above its own lines: "For Join all at halfway:" for a crossing that misses by more than 0.5 m and up to 5 m, and "For hand fixing:" for the other flaws listed under What it refuses and why. For each layer it then judges the copy **Build Surface** makes, which joins every crossing that misses by 5 m or less itself. It says "Build Surface's checks pass on layer" and the layer's name, or "Build Surface's checks still refuse layer" with the name and the count of places ringed, and "Build Surface would leave out polyline(s)" with their numbers when the build would leave polylines out after its joins and build from the rest. When that copy joins at least one crossing in the layer, the lines read "Build Surface's checks pass on layer Roof once it joins 1 crossing(s) of 5 m or less in its own copy" or "Build Surface's checks still refuse layer Roof after it joins 1 crossing(s) of 5 m or less in its own copy: 1 place(s) ringed". Each layer is judged on its own, so a clash between layers, or with the picks, is not in these lines: a build of several layers checks them together. The run ends with "Cleaning polylines: finished," and the counts of edits and of places ringed. When the run warned, an alert titled **Clean Polylines** opens too, and it lists the same lines. The whole run is one undo step.
6. Decide each ring yourself. If the polylines are one horizon, right click the ring and choose **Join here at halfway**, or right click anywhere on the canvas and choose **Join all at halfway** to join every ring that misses by 5 m or less, except rings on a hidden or locked polyline. They join at the mean height, and the console says, for example, "Polylines 1 and 3: joined at the halfway height 80.00 at (1050.000, 1100.000), they missed by 3.00 m". If they are two blocks, leave it.

![Geology workspace, plan view, the three polylines of layer Seam A roof selected after the run: a ring on the crossing of polylines 1 and 3, none on polylines 1 and 2.](images/01-clean-polylines-ring-plan.svg)

![Geology workspace, the Clean Polylines row of the activity console opened after the run: the start line, the joined line, the shared vertex line, the warnings for layer Seam A roof, the finished line.](images/02-clean-polylines-console.svg)

<a name="rings-and-the-ring-menu"></a>**Rings and the ring menu.** **Clean Polylines** and **Build Surface** both ring the places they leave for you. Right click a ring for the rows that repair it. Vertices are numbered from one, as the **Vertices** table numbers them.

- **Join here at halfway**: only on a ring where the polylines meeting at that place together miss by 5 m or less (highest minus lowest) and are all on one layer. It joins every one of them at their mean height. Where more than two meet and the console has numbered every one, the row reads "Join polylines 1, 2 and 3 here at halfway".
- **Delete vertex N** and **Show vertex N in the table**: one pair for each ringed polyline that has a vertex at the ring, N being that vertex. On a ring of two polylines or more each row names its polyline by the number the console gave it, for example "Delete vertex 3 of polyline 1" and "Show vertex 3 of polyline 1 in the table".
- **Clean this polyline**: only on a ring that concerns one polyline.
- A ring that touches a hidden polyline is not drawn, so it cannot be right clicked.
- No row edits a locked polyline: on a locked polyline only **Show vertex N in the table** (or **Show vertex N of polyline S in the table**) is offered, and **Join here at halfway** needs every polyline meeting there unlocked.
- Right click anywhere on the canvas, on a ring or not: **Join all at halfway** while any ring can be joined, and **Clear rings** while any ring is kept.
- Rings stay until **Clear rings**, an undo or redo, the next **Build Surface**, or leaving the project. A ring also goes when a ring row repairs it, or when an edit to its polyline removes the place it marked. An edit to any other polyline meeting at a crossing ring removes that ring too. A **Clean Polylines** run or a join takes its polylines whole: it drops every ring that lies only on polylines it took, not just the one joined, and rings again what those polylines still show. Rings that touch a polyline it did not take stay, as does a ring that names no polyline. Rings are not saved in the project and are not in the undo history; what a ring row changes is.

### Options and defaults
| Option | Default | What it does |
| --- | --- | --- |
| Joined by **Clean Polylines** itself | 0.5 m or less in height | Polylines meeting within this are joined at the halfway height. |
| Joined by **Join all at halfway** or **Join here at halfway** | 5 m or less | Polylines missing by more are left for hand fixing, usually two fault blocks. |
| Repeated points merged | 0.5 m or less apart in height | Points on one place in plan merge to their mean height. Further apart they are ringed. |
| Height dropped | 20 m off both neighbours | A single vertex this far off is dropped, as is a vertex at RL 0 in a polyline that is not all at 0. |

**Clean Polylines** has no dialog, so these are fixed. The pass runs in this order on each layer: repeated points, spikes, doubling back and loops in each polyline; bad heights; stretches where two polylines run along each other, where the shorter loses the shared stretch; then crossings. A last check names what would still stop a build.
### What it refuses and why
- With no open polyline selected the tool opens the **Pick from View** prompt, and **Done** stays disabled until one is picked. The canvas right-click entry is shown only while open polylines are selected.
- "Nothing to clean: Build Surface's checks pass on layer(s) Roof and Floor": the run changed nothing, warned about nothing and every layer passes. A run that took one polyline, such as **Clean this polyline**, names the polyline instead, for example "Nothing to clean: Build Surface's checks pass on polyline 3 of layer Roof". When it changes nothing but leaves something, there is no such line: the warnings and the finished line's "0 edit(s)" say it. "Nothing to clean in the selected polylines" is a warning when nothing in the selection was an open polyline.
- Hidden and locked polylines are left out. When none of the selected polylines is left, it warns "No selected polyline can be cleaned (hidden or locked)" and does not run.
- "Polyline 4 left as drawn: it has arcs" and "Polyline 4 left as drawn: it has non-finite coordinates": that polyline is skipped but keeps its place in its layer's numbering, and the layer line counts it.
- Flaws it does not change are listed as "For hand fixing: ..." warnings and ringed: a polyline with fewer than two distinct vertices, one that ends where it starts, turns back or crosses itself, two points at one place and far apart in height, polylines running along each other, polylines that pass close without meeting, and polylines missing by more than 5 m. Where all the polylines meeting at a place miss by 5 m or less together, and by more than 0.5 m, they get "For Join all at halfway: ..." instead; a crossing pair inside a meeting that misses by more than 5 m in all is "For hand fixing: ...", even when that pair alone misses by 5 m or less. "For hand fixing: Build Surface still refuses ..." has no place, so it is listed but not ringed.
- After the list, for each layer, either "Build Surface's checks pass on layer" with the layer's name, or "Build Surface's checks still refuse layer" with the name and the count of places ringed, for example "Build Surface's checks still refuse layer Roof: 1 place(s) ringed". The count is the rings drawn, so a refusal with no place is listed but not counted. When the build's own copy joins crossings first, the lines read "Build Surface's checks pass on layer Roof once it joins 1 crossing(s) of 5 m or less in its own copy" or "Build Surface's checks still refuse layer Roof after it joins 1 crossing(s) of 5 m or less in its own copy: 1 place(s) ringed". A polyline that misses at least two others by more than 5 m each, all above or all below them by about the same amount, is named as the likely one to fix.
- A ring offers only the rows its polylines allow: see Rings and the ring menu, under Steps above.
### Related tools
- [Split at Crossings](../polyline-vertices/README.md#2-split-at-crossings), [Remove Between Crossings](../polyline-vertices/README.md#3-remove-between-crossings)
- [Thin Polylines](../polyline-vertices/README.md#11-thin-polylines), [Smooth Polylines](../polyline-vertices/README.md#12-smooth-polylines)
- Build a surface from the cleaned polylines: [surfaces page](../surfaces/README.md)

---

## 3. Remove Last Vertex
### What it does
Takes back the last vertex of the polyline you are drawing.
### Why a geologist uses it
Hand drawing slips. A click lands in the wrong place and you want that one vertex gone without losing the polyline so far.
### Where it is
Geology workspace: **Geology Design > Draw > Remove Last Vertex**. The Backspace key does the same.
### Before you start
Make a layer active, choose **Create Polyline** and place at least one vertex. On **Create Line** each segment is saved as it is drawn, so this deletes the segment just saved, as one undo step, and you draw on from its start.
### Steps
1. Choose **Geology Design > Draw > Create Polyline** and click the vertices of the polyline.
2. Choose **Geology Design > Draw > Remove Last Vertex**, or press Backspace. The last vertex placed goes, and the polyline being drawn ends at the vertex before it. Each further use takes back one more.
3. Click on from there, press Enter and choose **Open** or **Closed**. The polyline is saved with the vertices you see. A polyline of two vertices is saved open at once, with no menu.

![Geology workspace, plan view, a polyline being drawn with its third vertex, near (1200, 1100), taken back so two vertices remain, near (1000, 1100) and (1100, 1100).](images/03-remove-last-vertex-plan.svg)
### Options and defaults
None.
### What it refuses and why
- Greyed while no vertex is placed, and while the **Open** or **Closed** menu for finishing the polyline is up.
- Carrying on or redrawing a polyline, it stops at that polyline's own vertex: greyed when only that vertex is left.
### Related tools
[Next Vertex](#4-next-vertex), [Carry On a Polyline](#6-carry-on-a-polyline)

---

## 4. Next Vertex
### What it does
Opens a panel that adds the next vertex of the polyline you are drawing from numbers you type, instead of from a click.
### Why a geologist uses it
A click is only as exact as your hand. When you know where the next vertex goes, as an X, Y and RL or as a bearing, a distance and a dip from the last vertex, you type it and it lands exactly there.
### Where it is
Geology workspace: **Geology Design > Draw > Next Vertex...**
### Before you start
Make a layer active and choose **Create Polyline** or **Create Line** first. The entry is greyed for any other tool. The panel starts at the polyline's last vertex, or at the cursor before there is one. It closes when you change to a tool that does not draw polylines.
### Steps
1. Choose **Create Polyline** or **Create Line**, then **Geology Design > Draw > Next Vertex...**
2. To place a vertex at a known point, type its **X**, **Y** and **Z** in the top fields of the **Next Vertex** panel and click the top **Add Vertex**.
3. To step from the last vertex, set **Bearing**, **Distance** and **Dip** under **From the last vertex** and click that group's **Add Vertex**. For example, from (1000, 1100, 79), **Bearing** 90, **Distance** 100 and **Dip** 0 add (1100, 1100, 79).
4. Go on adding vertices, by either group or by clicking. After each one the top fields show the polyline's new last vertex.
5. Click **Close** and finish the polyline as usual: on **Create Polyline**, press Enter and choose **Open** or **Closed**. Enter in a field of the panel adds a vertex from that group, as its **Add Vertex** does, and never finishes the polyline.

![Geology workspace, the Next Vertex panel with X 1200, Y 1100, Z 77 typed above, and Bearing 90, Distance 100, Dip 0 under From the last vertex, each group with its Add Vertex button.](images/04-next-vertex-panel.svg)
### Options and defaults
| Option | Default | What it does |
| --- | --- | --- |
| **X**, **Y**, **Z** | The last vertex, else the cursor | The point to add as typed. **Z** is the height. |
| **Bearing**, **Distance**, **Dip** | 0, 0, 0 | A step from the last vertex: degrees clockwise from grid north, level metres, where a negative distance steps back, and degrees above level. **Dip** 0 keeps the height. |
### What it refuses and why
- **Add Vertex** is greyed while the **Open** or **Closed** menu is up, and the one under **From the last vertex** until a vertex is placed. Nothing is added when no layer is active, or when the point is where the polyline already ends. On a section the bearing field is replaced by "The bearing follows the section; a negative distance goes left." and a point off the plane is moved onto it with a console line such as "Moved 0.40 m onto the section".
### Related tools
[Remove Last Vertex](#3-remove-last-vertex), [Copy Along a Polyline](#5-copy-along-a-polyline)

---

## 5. Copy Along a Polyline
### What it does
Appends the vertices between two vertices of an existing polyline to the polyline you are drawing.
### Why a geologist uses it
A new polyline often runs along a boundary you have already drawn for part of its length. Copying the run keeps the two exactly together, with no second line of clicks that nearly matches.
### Where it is
Geology workspace: **Geology Design > Draw > Copy Along a Polyline**
### Before you start
Locked polylines can be copied from. Hidden polylines cannot. If no polyline is being drawn, the entry starts one with the **Create Polyline** tool, so the copied run begins the new polyline. A layer must be active.
### Steps
1. Optionally choose **Create Polyline** and place the vertices that come before the copied run.
2. Choose **Geology Design > Draw > Copy Along a Polyline**. The banner reads "Click the vertex where the copy starts", with "Esc cancels". Click the vertex of the existing polyline where the run starts.
3. The banner reads "Click the vertex where the copy ends, on the same polyline". Click the vertex where the run ends. The run, both clicked vertices included, is added to the polyline being drawn in the order you clicked them, with the heights it has on that polyline. An arc is copied as points along it. An open polyline is copied back along itself when the end vertex comes before the start; on a closed polyline the run goes the shorter way round. A vertex already at the end of the polyline being drawn is not added twice, and a run that comes back to the polyline's first vertex closes the polyline there. On a section the run is moved onto the section's plane.
4. The console gives the count of vertices added, for example "Copied 2 vertices along the polyline". Go on drawing, then press Enter and choose **Open** or **Closed**.

![Geology workspace, plan view, a new polyline starting at (1000, 1200, 80) that follows vertices 2 and 3 of an existing polyline, at (1100, 1100, 79) and (1200, 1100, 77).](images/05-copy-along-polyline-plan.svg)
### Options and defaults
None.
### What it refuses and why
- Greyed while the **Open** or **Closed** menu for finishing the polyline is up.
- A click away from every vertex of a polyline is ignored, and so is a second click on the vertex the copy started from. The banner stays until you pick or press Esc.
### Related tools
[Carry On a Polyline](#6-carry-on-a-polyline), [Redraw Between Vertices](#7-redraw-between-vertices)

---

## 6. Carry On a Polyline
### What it does
Continues an existing open polyline from one of its ends, so the new vertices join the same polyline.
### Why a geologist uses it
A polyline drawn to the edge of the data often has to go further when a new hole or section comes in. Carrying on keeps one polyline, with its name, layer and colour, where a second polyline would have to be fused to it.
### Where it is
Geology workspace: **Geology Design > Draw > Carry On a Polyline**
### Before you start
Pick an open polyline on an unlocked layer. Nothing may be half drawn. Locked and hidden polylines are not picked. Esc before the pick drops the request.
### Steps
1. Choose **Geology Design > Draw > Carry On a Polyline**. The banner reads "Click near the end of a polyline". Click the polyline near the end to carry on from. The end nearer the click starts the line.
2. Add the new vertices by clicking, or with **Geology Design > Draw > Next Vertex...**
3. Press Enter. With one new point the polyline is finished open at once; with more, choose **Open** or **Closed**. The new vertices join the same polyline. Carried on from its last vertex they follow it; carried on from its first they go in front of it, so the polyline keeps its direction. **Closed** joins the far end to the last point drawn. One undo takes the new vertices off.

![Geology workspace, plan view, a polyline with four vertices after Carry On a Polyline: the new last vertex at (1300, 1100, 77) added to the former end at (1200, 1100, 77).](images/06-carry-on-polyline-plan.svg)
### Options and defaults
None.
### What it refuses and why
- Greyed while a polyline is half drawn and while the **Open** or **Closed** menu is up.
- On a closed polyline: "A closed polyline has no end to carry on from". The polyline is unchanged.
- If the polyline is edited before you finish: "The polyline changed, pick it again". Nothing is written.
### Related tools
[Redraw Between Vertices](#7-redraw-between-vertices), [Copy Along a Polyline](#5-copy-along-a-polyline)

---

## 7. Redraw Between Vertices
### What it does
Replaces the run of a polyline between two of its vertices with new points you draw.
### Why a geologist uses it
Part of an interpreted polyline is wrong but its ends are right. Redrawing the middle keeps the two good vertices and the one polyline, where deleting vertices and redrawing the line by hand would not.
### Where it is
Geology workspace: **Geology Design > Draw > Redraw Between Vertices**
### Before you start
Pick a vertex of a polyline on an unlocked layer. Closed polylines are taken too, and a closed polyline is redrawn the shorter way round. Nothing may be half drawn. Esc before the first pick drops the request.
### Steps
1. Choose **Geology Design > Draw > Redraw Between Vertices**. The banner reads "Click the vertex where the redraw starts". Click the vertex of the polyline where the new part starts.
2. The banner reads "Draw the new part, then click the vertex where it ends". Place the new points by clicking, or with **Geology Design > Draw > Next Vertex...**
3. Click the vertex of the same polyline where the new part ends. The vertices between the two clicked vertices go, and the points you drew take their place; the two clicked vertices stay. The console gives the vertices taken out and the points drawn in, for example "Redrew the run: 1 vertex taken out, 1 point drawn in". One undo puts the polyline back.

![Geology workspace, plan view, a polyline redrawn between vertices 2 and 4: the former run through (1200, 1100) replaced by a run through (1200, 1150, 78).](images/07-redraw-run-plan.svg)
### Options and defaults
None.
### What it refuses and why
- Greyed while a polyline is half drawn and while the **Open** or **Closed** menu is up.
- Enter and a right click do not finish a redraw. The console repeats "Draw the new part, then click the vertex where it ends".
- If the polyline is edited meanwhile: "The polyline changed, pick it again". Nothing is written.
### Related tools
[Carry On a Polyline](#6-carry-on-a-polyline), [Copy Along a Polyline](#5-copy-along-a-polyline)

---

## 8. Reverse Polyline Direction
### What it does
Turns each selected polyline round, so its last vertex becomes its first, and leaves its shape and heights where they are.
### Why a geologist uses it
The vertex table numbers a polyline's vertices from its first. Reversing lets you make a set of polylines run the same way, or put the end you want to work on first.
### Where it is
Geology workspace: **Geology Design > Edit > Reverse Polyline Direction**. The left toolbar in the Geology workspace has a button with the tooltip *Reverse Polyline Direction*.
### Before you start
Select one or more polylines, open or closed, and the tool runs at once. The entry and the button are always enabled; with no polyline selected they open the **Pick from View** prompt "Select the polylines to reverse.", and **Done** stays disabled until at least one is picked, then the tool runs. Polylines that are hidden, on a locked layer or frozen are left alone.
### Steps
1. Select the polylines and choose **Geology Design > Edit > Reverse Polyline Direction**, or click the toolbar button.
2. Open the vertex table. The rows run the other way: the former last vertex is row 1 and the former first vertex is the last row. The line on the canvas has not moved.
3. Read the console: "Reversed" with the count of polylines turned round, for example "Reversed 2 polylines". The run is one undo step, however many polylines were selected.

![Geology workspace, plan view, one polyline from (1000, 1100, 79.0) to (1200, 1100, 77.0): vertex numbers 1, 2, 3 run from the west end before, and from the east end after Reverse Polyline Direction.](images/08-reverse-polyline-direction-plan.svg)
### Options and defaults
None.
### What it refuses and why
- With no polyline selected, the **Pick from View** prompt opens and **Done** stays disabled until one is picked. Polylines selected and then hidden are counted as hidden, not picked again.
- Console "No selected polyline was reversed", followed by a line for each reason: on a locked layer, locked (frozen polylines included), hidden, or reads the same reversed, for example "Left 1 locked polyline as it was". Nothing changes. A mixed selection reverses the rest and lists the polylines it left out the same way.
### Related tools
[Clean Polylines](#2-clean-polylines), [Carry On a Polyline](#6-carry-on-a-polyline)

---

## 9. Drape Following Triangles
### What it does
Lays the selected polylines on the selected surface, adding a vertex wherever a polyline crosses a triangle edge, so each polyline follows the surface between its vertices.
### Why a geologist uses it
**Drape to Topography** moves only the vertices a polyline has, so a long span stays a straight line between two draped heights while the surface bends under it. This one lays the polyline on the surface along its whole length.
### Where it is
Geology workspace: **Geology Design > Surface > Drape Following Triangles**.
### Before you start
A surface must be loaded in the project: any loaded triangulation, for example one made by [Build Surface](../surfaces/README.md#3-build-surface). Arming the tool clears the selection, so choose the polylines and then the surface after you arm it.
### Steps
1. Choose **Geology Design > Surface > Drape Following Triangles**. The banner reads "Select designs" and "Polylines will follow the surface between their vertices". Select the polylines. A panel titled **Drape to Topography** shows how many are selected, for example "1 selected". Press **Confirm Selection** or Enter.
2. The banner reads "Select topographies", still with "Polylines will follow the surface between their vertices". Click the surface, then **Confirm Selection**. With more than one surface selected, each place takes the uppermost.
3. Each polyline gains a vertex at every triangle edge it crosses in plan, and every vertex over the surface takes the surface's height there. The console line "Draped" gives two counts: the vertices that lie over the surface, added ones included, then those whose height changed, for example "Draped 12 vertices; 12 changed elevation". The tool is put down and the polylines are selected. One undo restores them.

![Geology workspace, plan view, a polyline from (1060, 1040) to (1140, 1100) over the roof surface of S1 to S3: its ends go from RL 70.0 to 78.8 and 77.2, with new vertices between them.](images/09-drape-following-triangles-plan.svg)
### Options and defaults
None.
### What it refuses and why
- **Confirm Selection** is greyed with nothing selected. Enter then warns "Select one or more design objects to drape" or "Select one or more topographies to drape onto". Esc cancels the tool. A circle cannot be selected.
- Console "None of the selected design vertices intersect the selected topographies": no vertex lies over the surface, so nothing changes.
- A vertex outside the surface stays as drawn. A span with a bulge gets no added vertices.
### Related tools
[Build Surface](../surfaces/README.md#3-build-surface), [Thin Polylines](../polyline-vertices/README.md#11-thin-polylines)
