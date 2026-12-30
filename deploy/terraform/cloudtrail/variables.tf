variable "name" {
  description = "Prefix for the queue, rule and role names."
  type        = string
  default     = "tidemark-cloudtrail"
}

variable "tags" {
  description = "Tags for every resource the module creates."
  type        = map(string)
  default     = {}
}
