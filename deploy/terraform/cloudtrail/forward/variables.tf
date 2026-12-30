variable "name" {
  description = "Prefix for the rule and role names. Match the home module's."
  type        = string
  default     = "tidemark-cloudtrail"
}

variable "event_bus_arn" {
  description = "The home module's event_bus_arn output."
  type        = string
}

variable "tags" {
  description = "Tags for every resource the module creates."
  type        = map(string)
  default     = {}
}
