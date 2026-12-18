# celeiro on AWS from nothing: a VPC with two public subnets (no NAT gateway
# to pay for; the nodes' security group admits only the load balancer and
# peers) and ../modules/aws in it. In a VPC you already have, call
# ../modules/aws yourself (README.md).

data "aws_availability_zones" "up" {
  state = "available"
}

locals {
  azs = slice(data.aws_availability_zones.up.names, 0, 2)
}

resource "aws_vpc" "this" {
  cidr_block           = var.vpc_cidr
  enable_dns_hostnames = true
  tags                 = { Name = var.name }
}

resource "aws_internet_gateway" "this" {
  vpc_id = aws_vpc.this.id
  tags   = { Name = var.name }
}

resource "aws_subnet" "public" {
  count                   = length(local.azs)
  vpc_id                  = aws_vpc.this.id
  availability_zone       = local.azs[count.index]
  cidr_block              = cidrsubnet(var.vpc_cidr, 8, count.index)
  map_public_ip_on_launch = true
  tags                    = { Name = "${var.name}-${local.azs[count.index]}" }
}

resource "aws_route_table" "public" {
  vpc_id = aws_vpc.this.id
  route {
    cidr_block = "0.0.0.0/0"
    gateway_id = aws_internet_gateway.this.id
  }
  tags = { Name = var.name }
}

resource "aws_route_table_association" "public" {
  count          = length(aws_subnet.public)
  subnet_id      = aws_subnet.public[count.index].id
  route_table_id = aws_route_table.public.id
}

# S3 traffic stays in the VPC, free.
resource "aws_vpc_endpoint" "s3" {
  vpc_id          = aws_vpc.this.id
  service_name    = "com.amazonaws.${var.region}.s3"
  route_table_ids = [aws_route_table.public.id]
}

module "celeiro" {
  source          = "../modules/aws"
  name            = var.name
  vpc_id          = aws_vpc.this.id
  subnet_ids      = aws_subnet.public[*].id
  bucket_name     = var.bucket_name
  node_count      = var.node_count
  instance_type   = var.instance_type
  arch            = var.arch
  disk_gb         = var.disk_gb
  certificate_arn = var.certificate_arn
  ssh_key_name    = var.ssh_key_name
  ssh_cidrs       = var.ssh_cidrs
  ops_cidrs       = var.ops_cidrs
  github_mirror   = var.github_mirror
  env             = var.env
  dashboard_host  = var.dashboard_host
  api_host        = var.api_host

  depends_on = [aws_route_table_association.public, aws_vpc_endpoint.s3]
}
