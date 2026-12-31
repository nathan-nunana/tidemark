# Changes

Changes lists what changed in the last 2 hours, newest first, in the namespaces, clusters and AWS accounts your teams see. The chips at the top filter by source and show how many changes each has.

## Change sets

One change often shows up in several places. A merge in GitLab starts a pipeline, the pipeline pushes an image, Argo CD syncs the commit, and Kubernetes rolls out the new pods. Tidemark joins events into one change, called a change set, when they share an exact revision: a commit SHA, an image digest, a pipeline, or an Argo CD revision. The header counts both, such as "10 events, 6 changes".

Events are joined only on an exact match. Two changes that happened a minute apart in the same namespace stay apart, however related they look. If an event names revisions from two change sets, it bridges them and they become one.

Click a change to see its events in order, each with its source and time. **Replay from here** opens Replay at the change's first event with its service selected.

## Labels

- **Made outside CI**: no event in the change carries a commit, image or pipeline, and every one names who made it. It usually means someone changed it by hand, in a console or with `kubectl`. Changes by `unknown` or by a `system:` account, such as the autoscaler, never get the label.
- **Found late**: the agent found the change after the fact, when it started or after its watch dropped, so the time shown is when the object was last written, or when the agent's list finished if Kubernetes no longer says. The event reads "Found later: the agent wasn't watching then."
- **Received at**: shown on an event that wasn't found late but reached Tidemark 2 minutes or more after it happened, such as a CloudTrail event, which AWS delivers minutes late. Ranking still uses the time it happened.

When an agent stopped sending heartbeats for more than 2 minutes, a note above the list says when: "The agent for prod-eu-1 was offline from 10:42 to 10:51. Changes made then may be missing or found late." The same note shows on Replay.

## Who made it

The second line of each change is who made it. Tidemark takes the actor from the source and never guesses. When a source can't say, the actor is `unknown`:

- **Kubernetes** names the user only when the agent reads the audit log. Without it, every Kubernetes change is `unknown`. [Install on EKS](../install/eks.md#3-the-agent-and-the-audit-log) sets it up, and on other clusters the API server can send it [as a webhook](../install/another-cluster.md#a-cluster-that-isnt-on-eks).
- **Helm** records no one in a release, so Helm values diffs are always `unknown`.
- **Terraform** is `unknown` when CI doesn't send a user with the apply.
- **Argo CD** is `unknown` when it doesn't say who started a sync, and `argocd` when the sync was automated.
- **Flux** applies every revision itself, so its changes are by `flux`.

The [Sources](sources.md) screen says, for each source, whether it names who. Ranking doesn't count `unknown` as a person, so it gets no points for being made by hand.
