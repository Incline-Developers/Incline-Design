# Polyline Vertices in Incline Design

Written for Incline Design **v0.4.0-dev**.

This page covers the tools that cut control polylines where they cross and work on single vertices and the spacing between them, with the **Recent functions** list and the segment readout of **Measure Distance**. It follows [Control Polylines](../control-polylines/README.md), which says what a control polyline is and how to draw and clean one.

## Contents

1. [Concepts](#1-concepts)
2. [Split at Crossings](#2-split-at-crossings)
3. [Remove Between Crossings](#3-remove-between-crossings)
4. [Explode Polyline to Points](#4-explode-polyline-to-points)
5. [Edit Vertex](#5-edit-vertex)
6. [Insert Point](#6-insert-point)
7. [Fill Segment](#7-fill-segment)
8. [Insert Points at Spacing](#8-insert-points-at-spacing)
9. [Drag a Vertex](#9-drag-a-vertex)
10. [Nudge RL](#10-nudge-rl)
11. [Thin Polylines](#11-thin-polylines)
12. [Smooth Polylines](#12-smooth-polylines)
13. [Recent functions](#13-recent-functions)
14. [Measure Distance segment readout](#14-measure-distance-segment-readout)

---

## 1. Concepts

Where this fits: these tools serve [Modelling](../README.md#modelling), in the Publish Model stage of the geologist's life cycle, its steps 2 and 3. They are the finer tools for the control polylines that interpolate a surface between the holes, used as the polylines need them. They are the finer strokes of the same drawing: they put one vertex exactly where the interpretation says it goes. Next in the flow: [Surfaces](../surfaces/README.md).

The tools on this page are in the **Geology Design** menu of the Geology workspace, except **Edit Vertex**, on the polyline row under the viewport bar:

- **Split at Crossings**, **Remove Between Crossings** and **Explode Polyline to Points**: cut polylines where they meet, or break one apart.
- **Insert Point**, **Drag a Vertex**, **Nudge RL...**, **Thin Polylines...** and **Smooth Polylines...**: work on single vertices and the spacing between them.

The **Recent functions** list and the segment readout of **Measure Distance** help with both. What a control polyline is, why the polylines of one surface share a layer, and how **Clean Polylines** finds crossings that disagree in height are on the [Control Polylines](../control-polylines/README.md#1-concepts) page.

Tools that work on whole polylines take the selected polylines. They are always enabled, and a selection only prefills the tool's input; where a tool has a **Polylines** row, **Pick** sets it.

Where this page says the console, it means the activity console. It is closed at first; **View > Show Console** shows and hides it and remembers your choice. A warning or an error also opens an alert with its words.

---

## 2. Split at Crossings
### What it does
Cuts one polyline into separate polylines at every place a second polyline crosses it.
### Why a geologist uses it
Cut at a crossing, each piece of a polyline ends exactly on the other polyline, and you can keep, move or delete the pieces one at a time.
### Where it is
Geology workspace: **Geology Design > Split at Crossings**.
### Before you start
Select a polyline first if you like, and the tool takes it as the polyline to cut. Otherwise you click it. Both polylines must be shown, not frozen and not on a locked layer.
### Steps
1. Choose **Geology Design > Split at Crossings**. The banner reads "Click the polyline to split", with "Esc cancels". Click the polyline to cut, unless you selected it first. The banner now reads "Click the polyline that crosses it".
2. Click the polyline that crosses it. The first polyline is cut at every place the second crosses it, a vertex included, and is replaced by open pieces that each end on the crossing polyline. An open polyline crossed at one place gives two pieces. Each new vertex takes its height along the segment of the cut polyline it lies on; the height of the crossing polyline is not used. The crossing polyline is not changed. The console says "Split into", with the number of polylines, for example "Split into 2 polylines".
3. The tool stays armed for the next polyline. Press Esc to put it down. One undo gives the polyline back whole. The pieces keep the layer, colour and fill of the polyline. A closed polyline crossed at one place is opened there instead, and the console says "Opened the ring where the polyline crosses it".

![Geology workspace, plan view, polyline 1 from (1000, 1100, 79.0) to (1200, 1100, 77.0) cut into two polylines at its crossing with polyline 2, the new vertices at (1100, 1100, 78.0).](images/01-split-at-crossings-plan.svg)
### Options and defaults
None.
### What it refuses and why
- Console "No crossing on that polyline": the second polyline does not cross the first, or only meets an open polyline at its end. Nothing changes and the banner still asks for the crossing polyline.
- Console "The polyline changed, pick it again": the first polyline was edited after you picked it. Nothing is cut and the banner asks for the polyline to split again.
- Console "No shown, unlocked polyline under the cursor": the click found no polyline it may cut; locked, hidden and frozen polylines are passed over. Nothing changes, and a polyline already picked stays picked.
- Console "Click the polyline that crosses it": the second click was on the polyline being cut. Nothing changes.
### Related tools
[Remove Between Crossings](#3-remove-between-crossings), [Clean Polylines](../control-polylines/README.md#2-clean-polylines)

---

## 3. Remove Between Crossings
### What it does
Takes out the piece of a polyline that lies between the crossings either side of the cursor, or between a crossing and the polyline's end.
### Why a geologist uses it
A polyline drawn a little too far overshoots the polyline it should stop at. This trims the overshoot, or a stretch between two polylines you do not want, without typing a vertex.
### Where it is
Geology workspace: **Geology Design > Remove Between Crossings**.
### Before you start
Every polyline that is shown cuts, locked ones too. A hidden polyline does not. The polyline you click must be shown and not locked.
### Steps
1. Choose **Geology Design > Remove Between Crossings**. The banner reads "Click the piece to remove", with "Esc cancels".
2. Move the cursor along the polyline to trim. The piece a click would remove is drawn as a thick amber line, from the crossing on one side of the cursor to the crossing on the other, or from a crossing to the polyline's end.
3. Click the piece. A piece from the middle of an open polyline goes and leaves two polylines, each ending at a crossing. Only the vertices at the two crossings are added, each with its height along the segment of the clicked polyline it lies on. The console says "Removed a piece between crossings". At an end, the piece goes and the polyline stays one polyline, shorter. A closed polyline opens and stays one polyline. One undo puts it back. The tool stays armed.

![Geology workspace, plan view, polyline 1 crossed by polylines 2 and 3: the piece between the crossings at (1100, 1100, 78.0) and (1150, 1100, 77.5) is gone, two polylines are left.](images/02-remove-between-crossings-plan.svg)
### Options and defaults
None.
### What it refuses and why
- Console "No crossing on that polyline": nothing crosses the polyline you clicked, or it is a closed polyline crossed only once. No piece is drawn and nothing changes.
- Console "No shown, unlocked polyline under the cursor": the click found no polyline it may edit; locked, hidden and frozen polylines are passed over, and no piece shows while the cursor is on one. Nothing changes.
### Related tools
[Split at Crossings](#2-split-at-crossings), [Clean Polylines](../control-polylines/README.md#2-clean-polylines)

---

## 4. Explode Polyline to Points
### What it does
Replaces a polyline by one point on each of its vertices.
### Why a geologist uses it
**Build Surface** passes exactly through the points it keeps. A traced polyline becomes points you can select, move or delete one at a time. The surface build treats them like any other points and counts them as picks, though they are the polyline's interpretation, not picks measured at a hole: a control polyline over them overrides them as it would a pick.
### Where it is
Geology workspace: **Geology Design > Explode Polyline to Points**.
### Before you start
Click the polyline once the tool is armed. It must be shown and not on a locked layer.
### Steps
1. Choose **Geology Design > Explode Polyline to Points**. The banner reads "Select a polyline". The polyline under the cursor is highlighted.
2. Click the polyline. It is gone and a point stands on each of its vertices, at the vertex's X, Y and RL, on the polyline's layer and in its colour. The console says "Exploded polyline into", with the number of points, for example "Exploded polyline into 3 points".
3. The points are left selected. Points that all lie on one line, as a straight polyline gives, are not enough for **Build Surface** by themselves, which refuses a line of points. The tool is put down after one polyline. One undo gives the polyline back and takes the points away.

![Geology workspace, plan view, one polyline of three vertices replaced by three points at (1000, 1100, 79.0), (1100, 1100, 78.0) and (1200, 1100, 77.0).](images/03-explode-polyline-to-points-plan.svg)
### Options and defaults
None.
### What it refuses and why
- Console "No shown, unlocked polyline under the cursor": what was clicked is a point. Nothing changes and the tool stays armed.
- A click on nothing, a circle, or a locked, hidden or frozen polyline does nothing, says nothing and the tool stays armed.
- A bulge on an arc gives no point, only its vertices do. A vertex that sits exactly on the one before it gives no second point, nor does a closed polyline's last vertex when it repeats its first.
### Related tools
[Build Surface](../surfaces/README.md#3-build-surface), [Split at Crossings](#2-split-at-crossings)

---

## 5. Edit Vertex
### What it does
Opens the vertex table of the polyline you click, at the vertex nearest the click.
### Why a geologist uses it
To read and correct one vertex by its numbers: a height that disagrees with the hole, a position a metre out, or a bulge that bends the segment. You find the vertex on the canvas and retype it in the table.
### Where it is
- Geology workspace: the **Edit Vertex** button on the polyline row under the viewport bar.
### Before you start
Open a project with a polyline on a layer that is visible and not locked. Nothing needs to be selected, the tool takes the vertex nearest the click. The entry is greyed while **Fly Mode** is on.
### Steps
1. Click **Edit Vertex** on the polyline row. The canvas says "Select a polyline vertex".
2. Click close to the vertex. The **Edit Object** window opens on its **Vertices** tab with that vertex's row selected, and the tool is put down.
3. Retype the values in the row and choose **OK**. The change is one undo step.

![Geology workspace, the Edit Object window on its Vertices tab after Edit Vertex: row 2 of the polyline, its Z changed to 77.0, with the Apply, Cancel and OK buttons.](images/04-edit-vertex-sheet.svg)
### Options and defaults
None.
### What it refuses and why
- Console "No vertex of a shown, unlocked polyline under the cursor": no vertex of a polyline is near the click, or the polyline is hidden or locked, so its vertices cannot be opened this way. The tool stays armed.
### Related tools
[Insert Point](#6-insert-point), [Drag a Vertex](#9-drag-a-vertex), [Nudge RL](#10-nudge-rl)

---

## 6. Insert Point
### What it does
Adds a vertex where you click a polyline, on the segment itself, so the polyline keeps its shape.
### Why a geologist uses it
A vertex is the only place you can move, retype or tie a polyline. **Insert Point** gives you one exactly where you need it, between two vertices already there, with the height worked out along the segment so nothing else changes.
### Where it is
- Geology workspace: **Geology Design > Insert Point > At cursor**.
### Before you start
Open a project with a polyline on a layer that is visible and not locked. Nothing needs to be selected. The entry is greyed while **Fly Mode** is on.
### Steps
1. Choose **Geology Design > Insert Point > At cursor**. The canvas says "Click a polyline where the point goes" and "Esc cancels". Hover the polyline: a marker shows where the point would go.
2. Click the polyline where the point goes. The console says "Inserted 1 Segment point(s)". The new vertex lies on the segment where you clicked, next after the segment's first vertex. Its height is worked out along the segment, and on an arc it lies on the arc.
3. The tool stays armed for the next click, and Esc puts it down. Each click is one undo step.

![Geology workspace, plan view, a click on the polyline from (1000, 950, 80.0) to (1200, 950, 76.0) puts a new vertex on it at (1100, 950, 78.00), and the polyline keeps its shape.](images/05-insert-point-plan.svg)
### Options and defaults
None.
### What it refuses and why
- Console "No shown, unlocked polyline under the cursor": the click is off a polyline, or on a hidden or locked one. Nothing is added.
- Console "Too close to a vertex: click the segment away from its ends": the click is on a polyline but close to a vertex that is already there. Nothing is added.
### Related tools
[Fill Segment](#7-fill-segment), [Insert Points at Spacing](#8-insert-points-at-spacing)

---

## 7. Fill Segment
### What it does
Cuts the segment you click into equal parts no longer than a spacing, with a vertex at each cut.
### Why a geologist uses it
A long segment between two far vertices gives you only its two ends to adjust. **Fill Segment** puts evenly spaced vertices along it, with the height worked out along the segment, so the polyline keeps its shape and you can lift any of them.
### Where it is
- Geology workspace: **Geology Design > Insert Point > Fill Segment...**
### Before you start
Open a project with a polyline on a layer that is visible and not locked. Nothing needs to be selected. A small **Fill Segment** panel with the **Spacing** field docks in the viewport. The entry is greyed while **Fly Mode** is on.
### Steps
1. Choose **Geology Design > Insert Point > Fill Segment...** and set **Spacing** in the panel. The canvas says "Click the segment to fill" and "Esc cancels".
2. Hover the segment: markers show the vertices a click would add.
3. Click the segment away from its ends. It is cut into the fewest equal parts no longer than the spacing, measured in 3D and along the arc for an arc, and each new vertex takes its height along the segment. The console says "Filled the segment with", with the number of new vertices. For example, a straight segment 200 m long at **Spacing** 60 is cut into four parts of 50 m, with three new vertices.
4. The tool stays armed for the next segment, and Esc puts it down. Each fill is one undo step.

![Geology workspace, plan view, Fill Segment at Spacing 60 cuts the polyline from (1000, 950, 80.00) to (1200, 950, 76.00) into four parts with new vertices at X 1050, 1100 and 1150.](images/06-fill-segment-plan.svg)
### Options and defaults
| Option | Default | What it does |
| --- | --- | --- |
| **Spacing** | 5 m | The most the new vertices are apart, in metres, measured in 3D. The least is 0.001 m. It is kept and saved with the project, and changing it marks the project unsaved and is not an undo step. |
### What it refuses and why
- "The segment is no longer than the spacing": nothing is added.
- "No shown, unlocked polyline under the cursor" for a click off a polyline or on a hidden or locked one, and "Too close to a vertex: click the segment away from its ends" for a click close to a vertex: nothing is added.
- "That would add", the number of vertices, then "vertices; the most is 1000. Use a larger spacing, or split the segment with Insert Point and fill each part": the spacing would add more than 1000 vertices to the segment. Nothing is added, and the hover shows no markers.
### Related tools
[Insert Point](#6-insert-point), [Insert Points at Spacing](#8-insert-points-at-spacing)

---

## 8. Insert Points at Spacing
### What it does
Cuts every segment of the selected polylines into equal parts no longer than a spacing, with a vertex at each cut.
### Why a geologist uses it
To give whole polylines evenly spaced vertices in one step, so a later edit or a surface build has points to follow along the full run. Every vertex you drew stays, and the heights are worked out along each segment.
### Where it is
- Geology workspace: **Geology Design > Insert Point > At spacing...**
### Before you start
The entry is always enabled. Selecting one or more polylines, open or closed, that are shown and not locked prefills the **Polylines** row; **Pick** can also set it. Otherwise the dialog opens with a count of 0 and **Apply** is greyed.
### Steps
1. Select the polylines, or leave the selection empty and use **Pick** in the window.
2. Choose **Geology Design > Insert Point > At spacing...** The **Insert Point at Spacing** window opens and its **Polylines** row gives the count, for example "1 polyline(s) selected".
3. Set **Spacing** and choose **Apply**. Every segment of each polyline is cut into the fewest equal parts no longer than the spacing, measured in 3D, as **Fill Segment** cuts one. The vertices you drew stay, and each new vertex takes its height along its segment. The console says "Inserted", the number of new vertices on all the polylines, then "Spacing point(s)", for example "Inserted 3 Spacing point(s)", and the window closes.

![Geology workspace, the Insert Point at Spacing window with Spacing 60 m, the Cancel and Apply buttons, and the Polylines row reading 1 polyline(s) selected.](images/07-insert-points-spacing-dialog.svg)
### Options and defaults
| Option | Default | What it does |
| --- | --- | --- |
| **Spacing** | 10 m | Most distance between vertices, along the polyline, measured in 3D. The least is 0.001 m. It then holds the last spacing applied while the program stays open. |
### What it refuses and why
- "This spacing would add", the number of points, then "points, more than 100000; increase the spacing": the spacing would add more than 100000 points on all the polylines together. Nothing is added and the window stays open for another spacing.
- "No new Spacing points were found": every segment is already no longer than the spacing. The window closes.
### Related tools
[Fill Segment](#7-fill-segment), [Thin Polylines](#11-thin-polylines)

---

## 9. Drag a Vertex
### What it does
Arms the **Move** tool so that pressing a vertex and dragging it moves that vertex alone.
### Why a geologist uses it
To pull one vertex into place by eye, such as the end of a roof polyline out to a subcrop line, while every other vertex of the polyline stays where it was. In plan the height of the vertex does not change.
### Where it is
- Geology workspace: **Geology Design > Drag a Vertex**. It arms the same tool as the **Move Design** button on the left toolbar, and shares it with [Nudge RL](#10-nudge-rl).
### Before you start
Open a project with a polyline on a layer that is visible and not locked. Nothing needs to be selected, pressing a vertex selects its polyline. The entry is greyed while **Fly Mode** is on.
### Steps
1. Choose **Geology Design > Drag a Vertex**. While nothing is selected the canvas says "Select an item".
2. Press on the vertex, drag it and release. The polyline follows the pointer while you drag and stays where you let go, and only that vertex moves. In plan, and in any view but a section, X and Y are where you released and the RL does not change. In a section view the vertex moves in the plane of the section, so its RL can change.
3. Drags and nudges of the same vertex that follow join its undo step.

![Geology workspace, plan view, vertex 2 of a polyline dragged north from (1200, 950, 76.0) to about (1200, 1000, 76.0), the former position dashed grey, RL still 76.0.](images/08-drag-vertex-plan.svg)
### Options and defaults
None.
### What it refuses and why
- A press that is not on a vertex is an ordinary click or selection, and nothing is dragged. A press that does not move leaves the polyline as it was.
- A polyline on a hidden or locked layer is not dragged. Where one is picked even so, for example in a second open project, the console says "No shown, unlocked polyline under the cursor".
### Related tools
[Nudge RL](#10-nudge-rl), [Edit Vertex](#5-edit-vertex)

---

## 10. Nudge RL
### What it does
Raises or lowers one vertex of a polyline by a set step, leaving its X and Y alone.
### Why a geologist uses it
A vertex that sits a few tenths too high or too low is put right by a known amount, without retyping its RL or dragging it. Every press moves it by the same step, so the change is exact and easy to repeat.
### Where it is
Geology workspace: **Geology Design > Nudge RL...** It arms **Move Design** and opens the panel **Nudge RL**. The entry is greyed while **Fly Mode** is on.
### Before you start
A project must be open with a polyline on screen. You click the vertex, so no selection is needed. A polyline selected as a whole keeps the **Move** panel in place of **Nudge RL** until you click one of its vertices.
### Steps
1. Choose **Geology Design > Nudge RL...** The panel shows **Step** and "Click a vertex to nudge it", with **Raise** and **Lower** greyed.
2. Click the vertex. The panel now shows its **Vertex RL**, to three decimals.
3. Click **Raise** or **Lower**, or press the Up or Down arrow. Each press moves the vertex by **Step**, **Vertex RL** follows and the vertex stays held for the next press. For example, three presses of **Raise** at **Step** 0.1 take a vertex at RL 77.000 to 77.300.
4. To take the change back, press Ctrl+Z once: one undo takes back all the nudges and drags made on that vertex.

![Geology workspace, the Nudge RL panel after three presses of Raise on a vertex that started at RL 77.000: Step 0.1, Vertex RL 77.300, and the buttons Raise, Lower and Close.](images/09-nudge-rl-panel.svg)
### Options and defaults
| Option | Default | What it does |
| --- | --- | --- |
| **Step** | 0.1, then the last step used | How far one press of **Raise** or **Lower** moves the vertex, in metres, from 0.001 to 1000. The Up and Down arrows use it while the panel is open. |
### What it refuses and why
- **Raise** and **Lower** are greyed, and the panel says "Click a vertex to nudge it", until a vertex is held.
- With no vertex held, the Up and Down arrows do nothing and the console says "Click a vertex to nudge it".
- A vertex of a hidden or locked polyline is not picked, so it cannot be nudged. If its polyline is hidden or locked after it was held, a nudge leaves it where it is and the console says "The held vertex is on a hidden or locked polyline, so it stays where it is".
### Related tools
[Drag a Vertex](#9-drag-a-vertex), [Edit Vertex](#5-edit-vertex)

---

## 11. Thin Polylines
### What it does
Drops the vertices a selected polyline does not need, so its shape stays within a tolerance you set.
### Why a geologist uses it
A polyline traced by clicking or draped on a rough surface carries more vertices than its shape needs. A vertex goes only when the polyline without it stays within the tolerance of it, measured in 3D. The two ends of an open polyline, both ends of every arc, and the first vertex of a closed polyline and the vertex farthest from it always stay.
### Where it is
Geology workspace: **Geology Design > Thin Polylines...** The polyline row under the viewport bar has a **Thin Polylines** button too.
### Before you start
The entry is always enabled. The button is greyed while no project is open or **Fly Mode** is on. Selecting one or more visible, unlocked polylines first prefills the **Polylines** row; **Pick** can also set it. With none selected the dialog opens with a count of 0 and **Apply** is greyed.
### Steps
1. Select the polylines, or leave the selection empty and use **Pick** in the dialog.
2. Choose **Geology Design > Thin Polylines...**, or click the **Thin Polylines** button on the polyline row. The dialog gives the vertex count of the polylines now and after thinning, for example "Vertices: 5 now, 4 after". The polylines are drawn over the scene as they would be left, their kept vertices marked.
3. Set **Tolerance**. The count after and the drawing follow it. Opening the dialog again, or **Done** after **Pick**, keeps the tolerance typed.
4. Click **Apply**. The console says "Thinned", the number of polylines, then the number of vertices removed, for example "Thinned 1 polyline, 1 vertex removed" or "Thinned 2 polylines, 5 vertices removed". The dialog closes. Ctrl+Z brings the vertices back.

![Geology workspace, section view along the polyline, five vertices before thinning in grey and the four vertices left after Thin Polylines at Tolerance 0.1 m in orange.](images/10-thin-polylines-section.svg)
### Options and defaults
| Option | Default | What it does |
| --- | --- | --- |
| **Tolerance** | 0.1 m, then the last tolerance applied | A vertex goes when the polyline without it stays within this distance of it, measured in 3D. Typed, or set with the slider under it, which runs up to a little past the tolerance at which nothing more can go. |
### What it refuses and why
- With no editable polyline selected the dialog still opens, with a count of 0, and **Apply** stays greyed.
- **Apply** is greyed while the vertex count after is not lower than the count now, as at **Tolerance** 0.
### Related tools
[Smooth Polylines](#12-smooth-polylines), [Clean Polylines](../control-polylines/README.md#2-clean-polylines)

---

## 12. Smooth Polylines
### What it does
Rounds the corners of the selected polylines with a curve that stays within a tolerance of the original polyline.
### Why a geologist uses it
A polyline traced by clicking has sharp corners that a seam does not have, and a surface built through them carries the kinks. Each corner is cut back along its two edges, never past half of the shorter edge, and the cut is replaced by a curve. The two ends of an open polyline, arcs and the corners beside an arc stay as they are.
### Where it is
Geology workspace: **Geology Design > Smooth Polylines...**, right after **Thin Polylines...**
### Before you start
The entry is always enabled. Selecting one or more visible, unlocked polylines first prefills the **Polylines** row; **Pick** can also set it. With none selected the dialog opens with a count of 0 and **Apply** is greyed. Closed polylines are rounded at every corner.
### Steps
1. Select the polylines, or leave the selection empty and use **Pick** in the dialog.
2. Choose **Geology Design > Smooth Polylines...** The dialog opens with **Tolerance** and its **Polylines** row gives the count, for example "1 polyline(s) selected".
3. Set **Tolerance** and click **Apply**. Each rounded corner vertex is replaced by up to 17 vertices along the curve, each with its height carried along the edges. Where both edges are long enough, the middle of the curve is the tolerance from the old corner; beside a short edge the curve keeps closer to the corner. The console says "Smoothed", the number of polylines, "polyline(s),", then the number of corners and "corner(s) rounded", for example "Smoothed 1 polyline(s), 1 corner(s) rounded". The dialog closes. Ctrl+Z brings the corners back.

![Geology workspace, plan view zoomed to the corner of a polyline at (1100, 1100), the corner in grey and the rounded polyline after Smooth Polylines at Tolerance 0.5 m in orange.](images/11-smooth-polylines-plan.svg)
### Options and defaults
| Option | Default | What it does |
| --- | --- | --- |
| **Tolerance** | 0.5 m, then the last tolerance applied | The most the smoothed polyline may lie from the original, measured in 3D, from 0.001 m up. **Apply** is greyed unless it is above zero. |
### What it refuses and why
- With no editable polyline selected the dialog still opens, with a count of 0, and **Apply** stays greyed. The warning "Select one or more visible, unlocked polylines before smoothing" shows if you lock the polylines while the dialog is open and click **Apply**.
- "No corner to round; nothing smoothed": nothing changes and the dialog closes. A straight polyline gives this, as does a polyline of fewer than three vertices or one whose only corners are beside an arc.
### Related tools
[Thin Polylines](#11-thin-polylines), [Clean Polylines](../control-polylines/README.md#2-clean-polylines)

---

## 13. Recent functions
### What it does
Lists the **Geology Design** functions you used last, so a right click on empty space runs one again.
### Why a geologist uses it
Drawing and cleaning polylines repeats a few functions again and again. The list puts them under the cursor, newest first, so you do not go back to the menu each time.
### Where it is
Geology workspace: right click empty space in the view, and the list **Recent functions** opens at the cursor. Right click on a polyline and the usual menu has a **Recent functions** row just above **Close**. The number of lines is set in **File > Preferences > Interface > Recent functions shown**.
### Before you start
A line enters the list when you run that function from **Geology Design**, from the right click menu, or from the polyline row's **Set Z...**, **Insert Points at Crossings**, **Reverse Polyline Direction** and **Thin Polylines** buttons, which are **Geology Design** entries too. No other toolbar button adds a line. Putting an armed tool down again does not count. Opening a function's dialog counts, even when you then cancel it. The Geology list is separate from Production's and is kept when you quit.
### Steps
1. Use the functions as usual from **Geology Design**, the right click menu, or those four buttons.
2. With no tool armed, right click empty space. The list shows each function by its menu path, newest first, for example **Geology Design / Thin Polylines...**. Click a line: that function runs and the list closes.

![Geology workspace, the Recent functions list opened by a right click on empty space, with Reverse Polyline Direction on top and Thin Polylines under it.](images/12-recent-functions-list.svg)
### Options and defaults
| Option | Default | What it does |
| --- | --- | --- |
| **Recent functions shown** | 10 | How many lines the list shows: 10, 15 or 20. The list remembers the last 20 functions, and a function used again moves to the top and shows once. |
### What it refuses and why
- "No recent functions": the one greyed line shown before any function has been used.
- A line is greyed exactly when its **Geology Design** entry is greyed, for example **Drag a Vertex** while **Fly Mode** is on. With a tool armed, a right click opens no list. On **Create Polyline** it does what Enter does, and on **Create Line** and **Create Circle** it drops the part half drawn. With nothing half drawn, or on any other tool, it puts the tool down.
### Related tools
[Clean Polylines](../control-polylines/README.md#2-clean-polylines), [Thin Polylines](#11-thin-polylines)

---

## 14. Measure Distance segment readout
### What it does
In the Geology workspace, **Measure Distance** also reads the slope of a polyline segment: plan length, rise, bearing and grade.
### Why a geologist uses it
A geologist checking the dip of a polyline or the slope of a seam gets the rise, bearing and grade at once, without working them out by hand.
### Where it is
Geology workspace: the **Measure Distance** button of the toolbar along the bottom.
### Before you start
A polyline must be on screen. No selection is needed. Every other workspace shows the distance only.
### Steps
1. Click the **Measure Distance** button of the toolbar along the bottom and do not click in the scene. Move the cursor onto a segment of a polyline. The segment is drawn over in amber and the message gives its length in 3D, its plan length, rise, bearing, and grade in degrees and per cent, for example "200.010 metres · 200.000 m plan · -2.000 m rise · 090.00° bearing · -0.57° grade (-1.0%)".
2. Rise and grade are positive uphill, taken in the order the polyline's vertices run, and the bearing is clockwise from grid north. After **Reverse Polyline Direction** the same segment reads the rise and grade with the other sign and the bearing turned by 180°: the segment in the example would read +2.000 m rise, 270.00° bearing and +0.57° grade (+1.0%). A segment straight up or down reads "vertical" in place of plan length and bearing, with no per cent. Two clicks read the line between your two points in the same form.

![Geology workspace, plan view, Measure Distance armed over polyline 1 of layer Seam A roof, the segment under the cursor lit orange and the readout message in the banner at the top of the view.](images/13-measure-distance-readout.svg)
### Options and defaults
None.
### What it refuses and why
- No readout over empty space or over a segment of no length. After the first click the hover readout stops until you put the tool down with Esc or a right click and arm it again.
- In every other workspace the tool gives the distance only, for example "200.010 metres": no plan length, rise, bearing or grade, and no hover readout.
### Related tools
[Reverse Polyline Direction](../control-polylines/README.md#8-reverse-polyline-direction), [Fill Segment](#7-fill-segment)
