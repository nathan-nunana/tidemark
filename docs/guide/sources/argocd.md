# Argo CD

The agent watches Argo CD's Applications on its own when the cluster serves them, and logs `Argo CD's Applications aren't served here` when it doesn't. A finished sync shows as a change in the namespace the app deploys to. Argo CD's tracking label or annotation on each resource it manages, which it adds by default, names the app, so a rollout that Argo CD wrote while a sync ran joins that sync. An agent started before Argo CD was installed finds it at its next restart.

The sync's actor is the user Argo CD names in the Application. Argo CD writes it when someone syncs through its UI, CLI or API, but anyone who can patch Applications can write any name there. For the name to mean anything, let only Argo CD's own service accounts patch Applications, and likewise keep `create` on Events to the cluster's controllers, since a Warning Event can mark a rolling-out workload affected.

Check it: sync an app, and the Changes screen shows `Synced <app> to <commit>` with the rollout it caused in the same change.
