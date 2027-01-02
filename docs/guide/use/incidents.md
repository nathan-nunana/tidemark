# Incidents

Incidents puts a month of alerts on a calendar, for looking back and for telling people outside the team what happened. Alerts on one service whose firing times overlap count as one incident, so an outage that sets off three alerts shows once. Each incident sits on the day it started, or on the month's first day if it began the month before, on one line with its start time; one still firing says **firing** in place of the time. A day with more than three incidents shows the first two and a **more** button that opens the rest. The arrows move between months, back as far as the server keeps alerts.

Pick an incident to see:

- When it started, when it resolved and how long it lasted.
- The change Tidemark ranked most likely, marked as not confirmed, until someone records the real cause.
- **Cause and resolution**, the same as on the [Alerts](alerts.md) screen: what was recorded, by whom and when, and **Record what happened** to record it here, for an incident of any age.
- Its alerts, and **Open in Replay**, which opens the 2 hours around its start.

## Report for stakeholders

**Print or save as PDF** prints the month as a plain report: how many incidents there were and how many have a recorded cause, then one row per incident with when it started, the service, how long it lasted, its alerts, its cause and its resolution. A cause nobody recorded reads "Likely:" followed by the change Tidemark ranked first, so readers can tell a confirmed cause from a guess. Choose **Save as PDF** as the printer to keep a file.
