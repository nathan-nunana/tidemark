# Home region eu-west-1, with us-east-1 forwarded so IAM changes arrive.

terraform {
  required_version = ">= 1.5"
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = ">= 6.0"
    }
  }
}

provider "aws" {
  region = "eu-west-1"
}

provider "aws" {
  alias  = "us_east_1"
  region = "us-east-1"
}

module "tidemark_cloudtrail" {
  source = "../"
}

module "forward_us_east_1" {
  source        = "../forward"
  providers     = { aws = aws.us_east_1 }
  event_bus_arn = module.tidemark_cloudtrail.event_bus_arn
}

output "queue_url" {
  value = module.tidemark_cloudtrail.queue_url
}

output "reader_policy_json" {
  value = module.tidemark_cloudtrail.reader_policy_json
}
