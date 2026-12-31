# Chart values

Every value with its default and what it does, as the charts ship them. Tokens and keys never go in values: each chart takes them from Secrets you create, by name.

## Server chart

`deploy/helm/tidemark`:

```yaml
{{#include ../../../deploy/helm/tidemark/values.yaml}}
```

## Agent chart

`deploy/helm/tidemark-agent`:

```yaml
{{#include ../../../deploy/helm/tidemark-agent/values.yaml}}
```
