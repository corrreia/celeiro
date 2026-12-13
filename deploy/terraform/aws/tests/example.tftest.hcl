# terraform test: plans the example against a mocked AWS, no account needed.

mock_provider "aws" {
  mock_data "aws_availability_zones" {
    defaults = { names = ["eu-west-1a", "eu-west-1b", "eu-west-1c"] }
  }
  mock_data "aws_region" {
    defaults = { region = "eu-west-1" }
  }
  mock_data "aws_partition" {
    defaults = { partition = "aws" }
  }
  mock_data "aws_vpc" {
    defaults = { cidr_block = "10.42.0.0/16" }
  }
  mock_data "aws_ami" {
    defaults = { id = "ami-0123456789abcdef0", root_device_name = "/dev/xvda" }
  }
}

run "plans" {
  command = plan
  variables {
    bucket_name = "my-celeiro"
  }
  assert {
    condition     = length(aws_subnet.public) == 2 && output.bucket == "s3://my-celeiro"
    error_message = "two public subnets and the bucket"
  }
}
