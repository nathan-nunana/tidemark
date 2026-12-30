{{- define "tidemark-agent.name" -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "tidemark-agent.labels" -}}
app.kubernetes.io/name: tidemark-agent
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version }}
{{- end -}}

{{- define "tidemark-agent.selector" -}}
app.kubernetes.io/name: tidemark-agent
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}
