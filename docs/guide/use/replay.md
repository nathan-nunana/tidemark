# Replay

Replay opens on the [timeline](#timeline) of the latest alert, which reads like a log. **Map** beside it shows the same window as a map of your services, described first below.

On the map, Replay shows the last 2 hours: a map of your services, a row of changes and alerts under it to move through time, and a banner that says what is wrong at the moment you're looking at. Drag the slider or press **Play** to move through time. Play runs a minute of the incident each second at 1×, and starts at 2×; 5× is there for long windows. It stops at each change, alert and health change so you can read it; untick **Pause at each event** to run straight through. The arrows beside Play step to the previous or next event. The buttons in the map's corner zoom in, out and back to fit. Space plays or pauses, and the left and right arrow keys step too. The **Time** panel under the map opens on the part of the window with something in it, so a short incident fills the track; **Whole window** shows all 2 hours. Drag the bar above it to give the map more room; the arrow keys move it too, and Replay remembers where you left it. It opens where the latest alert fired, with the banner naming its most likely cause; with no alert it opens at the present, even when a workload failed and recovered earlier in the window, or at the start of the sample incident with `--demo`. A workload with a single pod shows failing for the seconds it restarts during an upgrade, because nothing was ready then. **Play from start** replays from the beginning of the window.

To look further back, pick a date and time beside the Time panel's controls and choose **Go**: Replay shows the 2 hours around it, from whatever the server still keeps (changes stay 90 days by default, see `--retention-days`). **Back to now** returns to the last 2 hours. The demo always plays its sample incident, so it has no time to pick.

## Timeline

Replay opens on the timeline of one alert, read top to bottom like a log, and so do the Alerts and Incidents screens when they open Replay. **Replay from here** on the Changes screen opens the map instead, since a change may have no alert to follow. The **Alert** picker chooses which alert; the timeline opens on the latest, or on the one at the moment a link names. When nothing alerted in the window, the timeline says so and links to the map.

- The rail in the middle labels each minute with its time and how long before or after the alert it was: T−4m, T0, T+2m.
- On the left, each change set sits at the minute it started, with who made it and its sources. The alert's three likeliest causes are marked #1 to #3.
- On the right, each service that was unhealthy gets a column, in the order it went unhealthy, with what it depends on under its name, from the [services file](../alerts/service-links.md). Its health is written in the column for as long as it lasted, such as "Port 5432 closed", in red while failing, orange while affected and green while healthy.
- A faint blue line runs from each change across the columns, so you can see what broke just after it. Ranked causes have a stronger line.
- The alert crosses the rail as a solid red line marked T0, and other alerts that fired as dashed ones. A hatched stretch on the rail is a time an agent was offline, when changes may have arrived late.
- The timeline starts 15 minutes before the alert, or at an earlier top cause. **Unfold** shows the whole window.
- **Look here first** gives the top cause's points, why it scored them and what it changed. The **Event log** below lists every change, health change, alert and agent return in order, with the time and the offset from the alert; the buttons show only changes, health or alerts.
- Click a change, on the left, in the causes above or in the event log, to see it in that card instead: every event in it, its diff, and its points if it was ranked. The up and down arrow keys move to the change before or after.
- Click a stretch of a service's health to see what it said, how long it lasted and which changes came in the 10 minutes before it. Click one of those to jump to it.
- Changes carry the same labels as on the [Changes](changes.md#labels) screen, such as **Made outside CI**, **Who is unknown** and **Arrived 6 min late**, on the left where there is room, in the card and in the log. The log's **risky** button shows only the changes that have one.
- **Copy as Markdown** above the event log copies the alert for a postmortem or an audit: when it fired and resolved, its top 3 likely causes with their points, a link back to Replay, and a table of every event in the stretch with its time, offset, source, object, who made it and its labels. It copies every event whatever the filter, and its times are in UTC, since a postmortem is read in many time zones. The causes are marked as a ranking, not a confirmed cause; record what really caused it as a finding on the [Alerts](alerts.md) screen.
- What you picked is marked on the timeline and in the log. Click it again, or **Back to #1**, to return to the top cause.

Switch to **Map** to see the same alert on the map. The address keeps the view, so a link you share from the map opens on the map.

## Colours

Blue marks what you selected and what changed. Red and orange mark trouble, green what is healthy, and the words beside them always say which:

- **Failing**, in red: none of the workload's pods are ready.
- **Affected**, in orange: only some pods are ready, or a rollout is stuck while its old pods still serve.
- No colour: healthy. The node shows its normal state, such as "4 of 4 ready".

The node's text gives the counts and the first Warning Event that explains them, such as `0 of 1 ready: Failed to pull image …`.

When your services name the app they belong to, each app gets a box, and apps that link to each other sit together, those with trouble first. A box's heading says **Failing** or **Affected** while something in it is. An app comes from the [services file](../alerts/service-links.md)'s `project`, a workload's `app.kubernetes.io/part-of` label, or its namespace; an AWS resource sits with what depends on it, or in **Shared** when several apps do. Inside a box, dashed areas show where things live, in the order the flow runs: the repository on GitLab or GitHub, the workloads in Kubernetes with their cluster, and the resources in AWS with their region and account. A service named only in an alert or the services file stays outside the areas, since Tidemark can't tell where it runs. The banner and the line by the clock name the tool an alert came from, such as **Alertmanager alert fired at 08:54**.

When something went wrong in the window, the map draws only the services that were unhealthy or alerted on, what they call, what calls them and the repositories that deployed to them. The title row says how many more are hidden; **Show all** draws every service, and **Only what went wrong** goes back. The rest close up, so the map stays small.

The **App** picker in the toolbar above the screen fades the other apps and scrolls to the one you choose. The pills in the map's title row count what is failing and affected at the slider's time; click them for the list, with the latest three events, and pick a service there to select its node. The key on the right says what the map's marks mean.

A node that changed in the last 3 minutes of replay time gets a blue ring and **Changed at** with the time. A merge and its rollout show on the service the rollout changed, not on the repository. While an alert fires, the node of its most likely cause has a dashed outline and a **Likely cause** tag. Links between services come from the [services file](../alerts/service-links.md). Each arrow points from a service to what it calls, so the map reads left to right with AWS resources on the right, and an arrow never points left, even between apps. Every repository that deployed something starts a row in the first column, in the app it deploys to, with a dashed **Deploys** line to what its merges rolled out to, so each app reads from start to end: the repository, the services it deploys, and what they call. A repository whose merges deployed nothing in the window sits in the first column too. A failure travels the other way: when payments breaks, checkout, which calls it, breaks next. The number on each unhealthy service's badge is the order it went unhealthy, so 1 is where the trouble started, usually next to the likely cause. **How it spread** on the Alerts screen gives the times. A link is blue when it touches the selected node and red or orange when both ends are unhealthy. While an alert fires, the links from the selected node to the alerting service are drawn thicker and the others fade.

The Time panel has a row of change markers and an **Alert** marker for each alert, with the time it fired shaded until it resolved. Health isn't repeated there: the map's cards say each service's health at the slider's time, and the [timeline](#timeline) view shows it over time. Each marker names its sources, such as `GitLab+Argo+K8s` for a change that went from a merge to a rollout. Markers take two rows at most; where more changes land close together, they fold into one marker with a count, such as `K8s +3`, whose tooltip lists them all, and alerts that fire close together fold the same way, as `Alert +1`. A likely cause always keeps a marker of its own, on another row if it must, so no marker covers another. Click a marker to jump to it and open the service it changed. The line beside the clock names the latest event and who made it. Times on another day than today carry the day, such as `30 Dec, 02:20`, and the Time panel's tick labels carry it when the window crosses midnight.

## The banner

The banner says, at the slider's time:

- the alert's title and when it fired, and which services weren't healthy, while an alert fires;
- which services weren't healthy and why, with no alert;
- when the alert fired and resolved, how long it lasted, and the last change before it resolved, once it has resolved;
- "All services are healthy" otherwise.

If no agent reports health yet, it says so, and Replay shows changes without colours.

## A node's details

Click a node to open its details over the corner of the map; click it again, or **×**, to close them. They name the node and its app, then its status at the slider's time, with its latest status under it when that differs, so you can tell whether something you're looking at is still broken.

**Changes** lists every change to it in the window, with who made it and changes after the slider's time faded. Click one to see its diff. When a source can't say who made it, it reads "who is unknown"; see [why the actor is unknown](changes.md#who-made-it). **Upstream** lists up to 3 recent changes to services this one depends on, with the path between them, such as `orders-db → checkout`. **Open in Changes** goes to the full list.

## Likely causes

While an alert fires, the banner names its most likely cause and the map tags that node. The top 3 are numbered on the Time panel's markers, ranked on the [timeline](#timeline), and the [Alerts](alerts.md) screen ranks them with their points. See [Likely causes](causes.md) for how to read them.

## Share a moment

**Copy link** in the toolbar copies a link that opens Replay at the slider's time with the same service selected. It works for anyone who can see those services, for as long as the server keeps what happened then. A link to a moment older than 2 hours opens the 2 hours around it.
