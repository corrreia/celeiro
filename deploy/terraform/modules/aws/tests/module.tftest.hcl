# terraform test: plans the module against a mocked AWS, no account needed.

mock_provider "aws" {
  mock_data "aws_region" {
    defaults = { region = "eu-west-1" }
  }
  mock_data "aws_partition" {
    defaults = { partition = "aws" }
  }
  mock_data "aws_vpc" {
    defaults = { cidr_block = "10.20.0.0/16" }
  }
  mock_data "aws_ami" {
    defaults = { id = "ami-0123456789abcdef0", root_device_name = "/dev/xvda" }
  }
}

variables {
  vpc_id      = "vpc-0123456789abcdef0"
  subnet_ids  = ["subnet-0aaaaaaaaaaaaaaaa", "subnet-0bbbbbbbbbbbbbbbb"]
  bucket_name = "corp-celeiro"
}

run "public_by_default" {
  command = plan
  assert {
    condition     = length(aws_lb.this) == 1 && !aws_lb.this[0].internal && length(aws_lb_listener.https) == 0
    error_message = "a public balancer, HTTP only"
  }
  assert {
    condition     = length(aws_s3_bucket.this) == 1 && length(aws_kms_key.this) == 1
    error_message = "a bucket and a key of its own"
  }
  assert {
    condition     = aws_s3_bucket_versioning.this[0].versioning_configuration[0].status == "Enabled" && [for r in aws_s3_bucket_lifecycle_configuration.this[0].rule : one(r.noncurrent_version_expiration).noncurrent_days if r.id == "history"] == [7]
    error_message = "the bucket keeps a week of history"
  }
  assert {
    condition     = length(aws_vpc_security_group_ingress_rule.from_lb) == 2
    error_message = "the balancer reaches :8080 and :8081"
  }
  assert {
    condition     = output.bucket == "s3://corp-celeiro"
    error_message = "the bucket"
  }
}

run "own_balancer_bucket_and_key" {
  command = plan
  variables {
    load_balancer             = "none"
    target_group_arns         = ["arn:aws:elasticloadbalancing:eu-west-1:123456789012:targetgroup/corp/0123456789abcdef"]
    router_security_group_ids = ["sg-0ccccccccccccccc0"]
    create_bucket             = false
    kms_key_arn               = "arn:aws:kms:eu-west-1:123456789012:key/11111111-2222-3333-4444-555555555555"
    permissions_boundary      = "arn:aws:iam::123456789012:policy/boundary"
    tags                      = { costcenter = "42" }
  }
  assert {
    condition     = length(aws_lb.this) == 0 && length(aws_security_group.lb) == 0
    error_message = "no balancer"
  }
  assert {
    condition     = toset(aws_autoscaling_group.node.target_group_arns) == toset(var.target_group_arns)
    error_message = "the nodes are in your target group"
  }
  assert {
    condition     = length(aws_vpc_security_group_ingress_rule.from_lb) == 2 && aws_vpc_security_group_ingress_rule.from_lb["group0:8080"].referenced_security_group_id == "sg-0ccccccccccccccc0"
    error_message = "your balancer's group reaches the router"
  }
  assert {
    condition     = length(aws_s3_bucket.this) == 0 && length(aws_s3_bucket_versioning.this) == 0 && length(aws_s3_bucket_lifecycle_configuration.this) == 0 && length(aws_kms_key.this) == 0
    error_message = "the existing bucket and key, untouched"
  }
  assert {
    condition     = output.kms == "aws-kms://eu-west-1/${var.kms_key_arn}" && aws_iam_role.node.permissions_boundary == var.permissions_boundary
    error_message = "the existing key; the boundary"
  }
  assert {
    condition     = strcontains(jsondecode(aws_iam_role_policy.node.policy).Statement[0].Resource, "arn:aws:s3:::corp-celeiro")
    error_message = "the role reaches the existing bucket"
  }
  assert {
    condition     = output.url == null && aws_launch_template.node.tags.costcenter == "42"
    error_message = "no url; tags"
  }
}

run "internal_https" {
  command = plan
  variables {
    load_balancer   = "internal"
    certificate_arn = "arn:aws:acm:eu-west-1:123456789012:certificate/11111111-2222-3333-4444-555555555555"
    lb_cidrs        = ["10.0.0.0/8"]
  }
  assert {
    condition     = aws_lb.this[0].internal && length(aws_lb_listener.https) == 1 && aws_lb_listener.http[0].default_action[0].type == "redirect"
    error_message = "an internal balancer, HTTPS, HTTP redirected"
  }
  assert {
    condition     = length(aws_vpc_security_group_ingress_rule.lb) == 2 && aws_vpc_security_group_ingress_rule.lb["10.0.0.0/8:443"].cidr_ipv4 == "10.0.0.0/8"
    error_message = "only your network reaches it"
  }
}

run "installs_the_dashboard" {
  command = plan
  variables {
    dashboard_host = "dash.example.com"
  }
  assert {
    condition     = module.bootstrap.env.CELEIRO_DASH_HOST == "dash.example.com" && !contains(keys(module.bootstrap.env), "CELEIRO_API_HOST")
    error_message = "the nodes are told the dashboard's hostname, and install it themselves"
  }
}

# How a cluster is stopped to restore its bucket (docs/backup.md).
run "no_nodes" {
  command = plan
  variables {
    node_count = 0
  }
  assert {
    condition     = aws_autoscaling_group.node.max_size == 0
    error_message = "a group without nodes"
  }
}
