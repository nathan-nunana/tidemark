# Flux

The agent watches Kustomizations when the cluster serves them, and logs `Flux's Kustomizations aren't served here` when it doesn't. A Kustomization that applies a new revision shows as `Applied <name> at <revision>` in its target namespace, with the rollouts it wrote and the GitHub or GitLab push of that commit in the same change. Flux labels what it applies, so nothing needs setting up.

An agent started before Flux was installed finds it at its next restart.
