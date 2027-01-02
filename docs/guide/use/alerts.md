# Alerts

Alerts lists every alert from the last 2 hours, newest first, each with its most likely cause and whether it is still firing. Times are shown alone for today and with the day otherwise, so an alert still open from an earlier day reads as one. Pick one to see:

- **Most likely cause**: the change at the top of the ranking, how long before the alert it came, who made it, and its score in points. Points add up across rules and can pass 100; compare causes by their reasons. When the source doesn't record who, it says so.
- **How it spread**: the likely cause, each service as it went failing or affected, the alert firing, anything changed on the alerting service before it resolved, and the resolve, in order. Changes elsewhere while it fired are left out.
- **What happened**: the map cut down to the alerting service's app and the cause's, with a small player. Press play, step between events or drag the slider to watch the incident.
- **Likely causes, ranked**: the top 3, each with a bar made of the points its reasons scored and a chip per reason. **Arrived late** marks a change that reached Tidemark after the alert fired. See [Likely causes](causes.md) for the rules.

**Open in Replay** opens Replay at the moment the alert fired, with the picked cause selected.

An alert Tidemark didn't store, such as one in a demo replay without an id, can't be ranked, and says so.
