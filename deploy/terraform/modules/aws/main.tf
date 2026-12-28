# celeiro on AWS, in a VPC and subnets you already have: an Auto Scaling
# group of Debian 13 instances, an S3 bucket and a KMS key reached through
# the instances' role, and optionally an Application Load Balancer.
# ../../aws calls it with a VPC of its own.
#
# Neither celeiro nor workerd reads EC2 instance-profile credentials, so a
# timer on each node copies the role's credentials (IMDSv2) into the file
# AWS_CREDENTIALS_FILE names, which both reread when it changes.

terraform {
  required_version = ">= 1.9"
  required_providers {
    aws = { source = "hashicorp/aws", version = "~> 6.0" }
  }
}

locals {
  creds_file = "/etc/celeiro/aws-credentials"
  lb         = var.load_balancer != "none"
  https      = local.lb && var.certificate_arn != null
  region     = data.aws_region.this.region
  bucket     = var.create_bucket ? aws_s3_bucket.this[0].bucket : var.bucket_name
  bucket_arn = "arn:${data.aws_partition.this.partition}:s3:::${local.bucket}"
  kms_arn    = var.kms_key_arn != null ? var.kms_key_arn : aws_kms_key.this[0].arn
  # Keys known at plan time, for for_each.
  router_sources = merge(
    local.lb ? { lb = aws_security_group.lb[0].id } : {},
    { for i, g in var.router_security_group_ids : "group${i}" => g },
  )
  kms = "aws-kms://${local.region}/${var.kms_key_arn != null ? var.kms_key_arn : aws_kms_key.this[0].key_id}"
}

data "aws_region" "this" {}
data "aws_partition" "this" {}

data "aws_vpc" "this" {
  id = var.vpc_id
}

data "aws_ami" "debian" {
  count       = var.ami_id == null ? 1 : 0
  most_recent = true
  owners      = ["136693071363"] # Debian
  filter {
    name   = "name"
    values = ["debian-13-${var.arch}-*"]
  }
}

data "aws_ami" "chosen" {
  filter {
    name   = "image-id"
    values = [var.ami_id != null ? var.ami_id : data.aws_ami.debian[0].id]
  }
}

# --- Security groups -------------------------------------------------------

resource "aws_security_group" "lb" {
  count  = local.lb ? 1 : 0
  name   = "${var.name}-lb"
  vpc_id = var.vpc_id
  tags   = merge(var.tags, { Name = "${var.name}-lb" })
  egress {
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    cidr_blocks = [data.aws_vpc.this.cidr_block]
  }
}

resource "aws_vpc_security_group_ingress_rule" "lb" {
  for_each          = local.lb ? { for p in setproduct(var.lb_cidrs, local.https ? [80, 443] : [80]) : "${p[0]}:${p[1]}" => p } : {}
  security_group_id = aws_security_group.lb[0].id
  cidr_ipv4         = each.value[0]
  ip_protocol       = "tcp"
  from_port         = each.value[1]
  to_port           = each.value[1]
}

resource "aws_security_group" "node" {
  name   = "${var.name}-node"
  vpc_id = var.vpc_id
  tags   = merge(var.tags, { Name = "${var.name}-node" })
  egress {
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    cidr_blocks = ["0.0.0.0/0"]
  }
}

# The load balancer's and yours: the router and its health check.
resource "aws_vpc_security_group_ingress_rule" "from_lb" {
  for_each = {
    for p in setproduct(keys(local.router_sources), [8080, 8081]) :
    "${p[0]}:${p[1]}" => { group = local.router_sources[p[0]], port = p[1] }
  }
  security_group_id            = aws_security_group.node.id
  referenced_security_group_id = each.value.group
  ip_protocol                  = "tcp"
  from_port                    = each.value.port
  to_port                      = each.value.port
}

resource "aws_vpc_security_group_ingress_rule" "cidrs" {
  for_each = merge(
    { for c in var.router_cidrs : "router:${c}" => { cidr = c, port = 8080 } },
    { for c in var.ops_cidrs : "ops:${c}" => { cidr = c, port = 8081 } },
    { for c in var.ssh_cidrs : "ssh:${c}" => { cidr = c, port = 22 } },
  )
  security_group_id = aws_security_group.node.id
  cidr_ipv4         = each.value.cidr
  ip_protocol       = "tcp"
  from_port         = each.value.port
  to_port           = each.value.port
}

resource "aws_vpc_security_group_ingress_rule" "cluster" {
  security_group_id            = aws_security_group.node.id
  referenced_security_group_id = aws_security_group.node.id
  ip_protocol                  = "tcp"
  from_port                    = 7400
  to_port                      = 7401
}

# --- Bucket and key ------------------------------------------------------

resource "aws_s3_bucket" "this" {
  count  = var.create_bucket ? 1 : 0
  bucket = var.bucket_name
  tags   = var.tags
}

resource "aws_s3_bucket_public_access_block" "this" {
  count                   = var.create_bucket ? 1 : 0
  bucket                  = aws_s3_bucket.this[0].id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

# What was deleted or overwritten stays readable for bucket_history_days, so
# the bucket can go back to how it was (docs/backup.md).
resource "aws_s3_bucket_versioning" "this" {
  count  = var.create_bucket ? 1 : 0
  bucket = aws_s3_bucket.this[0].id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_lifecycle_configuration" "this" {
  count      = var.create_bucket ? 1 : 0
  bucket     = aws_s3_bucket.this[0].id
  depends_on = [aws_s3_bucket_versioning.this]

  rule {
    id     = "history"
    status = "Enabled"
    filter {}
    noncurrent_version_expiration {
      noncurrent_days = var.bucket_history_days
    }
    expiration {
      expired_object_delete_marker = true
    }
  }
  # Leases and heartbeats, rewritten every few seconds; no restore reads them.
  dynamic "rule" {
    for_each = { leases = "workerd/v1/nodes/", heartbeats = "nodes/" }
    content {
      id     = rule.key
      status = "Enabled"
      filter {
        prefix = rule.value
      }
      noncurrent_version_expiration {
        noncurrent_days = 1
      }
    }
  }
}

resource "aws_kms_key" "this" {
  count               = var.kms_key_arn == null ? 1 : 0
  description         = "${var.name}: seals workers' secrets"
  enable_key_rotation = true
  tags                = var.tags
}

resource "aws_kms_alias" "this" {
  count         = var.kms_key_arn == null ? 1 : 0
  name          = "alias/${var.name}"
  target_key_id = aws_kms_key.this[0].key_id
}

# --- Identity ------------------------------------------------------------

resource "aws_iam_role" "node" {
  name                 = "${var.name}-node"
  permissions_boundary = var.permissions_boundary
  tags                 = var.tags
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "ec2.amazonaws.com" }
      Action    = "sts:AssumeRole"
    }]
  })
}

resource "aws_iam_role_policy" "node" {
  role = aws_iam_role.node.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      { Effect = "Allow", Action = ["s3:ListBucket"], Resource = local.bucket_arn },
      { Effect = "Allow", Action = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"], Resource = "${local.bucket_arn}/*" },
      { Effect = "Allow", Action = ["kms:Encrypt", "kms:Decrypt"], Resource = local.kms_arn },
    ]
  })
}

resource "aws_iam_instance_profile" "node" {
  name = "${var.name}-node"
  role = aws_iam_role.node.name
  tags = var.tags
}

# --- Nodes ---------------------------------------------------------------

# The dashboard and the API, installed by the first node, and the first admin's link.
module "bootstrap" {
  source         = "../bootstrap"
  dashboard_host = var.dashboard_host
  api_host       = var.api_host
}

module "cloud_init" {
  source        = "../cloud-init"
  github_mirror = var.github_mirror
  env = merge({
    CELEIRO_BUCKET          = "s3://${local.bucket}"
    AWS_REGION              = local.region
    AWS_CREDENTIALS_FILE    = local.creds_file
    CELEIRO_KMS             = local.kms
    CELEIRO_TRUSTED_PROXIES = data.aws_vpc.this.cidr_block
    # Long enough for a load balancer's health check to see 503.
    CELEIRO_DRAIN_SECONDS = "15"
  }, module.bootstrap.env, var.env)
  packages = var.extra_packages
  files = concat([
    { path = "/usr/local/sbin/celeiro-aws-credentials", permissions = "0755", content = file("${path.module}/aws-credentials.py") },
    {
      path        = "/etc/systemd/system/celeiro-aws-credentials.service"
      permissions = "0644"
      content     = "[Unit]\nDescription=Copy the instance role's credentials for celeiro\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nType=oneshot\nExecStart=/usr/local/sbin/celeiro-aws-credentials ${local.creds_file}\n"
    },
    {
      path        = "/etc/systemd/system/celeiro-aws-credentials.timer"
      permissions = "0644"
      content     = "[Unit]\nDescription=Refresh celeiro's AWS credentials\n\n[Timer]\nOnBootSec=0\nOnUnitActiveSec=10min\n\n[Install]\nWantedBy=timers.target\n"
    },
  ], var.extra_files)
  unit_after   = ["celeiro-aws-credentials.service"]
  before_start = ["systemctl daemon-reload", "systemctl start celeiro-aws-credentials.service", "systemctl enable --now celeiro-aws-credentials.timer"]
}

resource "aws_launch_template" "node" {
  name_prefix   = "${var.name}-"
  image_id      = data.aws_ami.chosen.id
  instance_type = var.instance_type
  key_name      = var.ssh_key_name
  user_data     = base64encode(module.cloud_init.user_data)
  tags          = var.tags

  iam_instance_profile {
    arn = aws_iam_instance_profile.node.arn
  }
  vpc_security_group_ids = [aws_security_group.node.id]
  metadata_options {
    http_tokens                 = "required"
    http_put_response_hop_limit = 1
  }
  block_device_mappings {
    device_name = data.aws_ami.chosen.root_device_name
    ebs {
      volume_size = var.disk_gb
      volume_type = "gp3"
      encrypted   = true
    }
  }
  tag_specifications {
    resource_type = "instance"
    tags          = merge(var.tags, { Name = "${var.name}-node" })
  }
  tag_specifications {
    resource_type = "volume"
    tags          = merge(var.tags, { Name = "${var.name}-node" })
  }
}

resource "aws_autoscaling_group" "node" {
  name                = var.name
  min_size            = var.node_count
  max_size            = var.node_count
  desired_capacity    = var.node_count
  vpc_zone_identifier = var.subnet_ids
  target_group_arns   = concat(aws_lb_target_group.router[*].arn, var.target_group_arns)
  # EC2 checks, not the load balancer's: /readyz answers 503 while draining,
  # and must not get a node replaced.
  health_check_type         = "EC2"
  health_check_grace_period = 120

  launch_template {
    id      = aws_launch_template.node.id
    version = aws_launch_template.node.latest_version
  }

  # A new launch template replaces nodes one at a time; each hands its
  # Durable Objects over as it stops.
  instance_refresh {
    strategy = "Rolling"
    preferences {
      min_healthy_percentage = floor(100 * max(var.node_count - 1, 0) / max(var.node_count, 1))
      instance_warmup        = 90
    }
  }

  dynamic "tag" {
    for_each = var.tags
    content {
      key                 = tag.key
      value               = tag.value
      propagate_at_launch = false
    }
  }
}

# --- Load balancer -------------------------------------------------------

resource "aws_lb" "this" {
  count              = local.lb ? 1 : 0
  name               = var.name
  internal           = var.load_balancer == "internal"
  load_balancer_type = "application"
  subnets            = coalesce(var.lb_subnet_ids, var.subnet_ids)
  security_groups    = [aws_security_group.lb[0].id]
  idle_timeout       = 3600 # WebSockets
  tags               = var.tags
}

resource "aws_lb_target_group" "router" {
  count                = local.lb ? 1 : 0
  name                 = "${var.name}-router"
  vpc_id               = var.vpc_id
  port                 = 8080
  protocol             = "HTTP"
  deregistration_delay = 15
  tags                 = var.tags
  health_check {
    port                = "8081"
    path                = "/readyz"
    interval            = 5
    timeout             = 2
    healthy_threshold   = 2
    unhealthy_threshold = 2
  }
}

resource "aws_lb_listener" "http" {
  count             = local.lb ? 1 : 0
  load_balancer_arn = aws_lb.this[0].arn
  port              = 80
  protocol          = "HTTP"
  tags              = var.tags
  default_action {
    type             = local.https ? "redirect" : "forward"
    target_group_arn = local.https ? null : aws_lb_target_group.router[0].arn
    dynamic "redirect" {
      for_each = local.https ? [1] : []
      content {
        port        = "443"
        protocol    = "HTTPS"
        status_code = "HTTP_301"
      }
    }
  }
}

resource "aws_lb_listener" "https" {
  count             = local.https ? 1 : 0
  load_balancer_arn = aws_lb.this[0].arn
  port              = 443
  protocol          = "HTTPS"
  certificate_arn   = var.certificate_arn
  tags              = var.tags
  default_action {
    type             = "forward"
    target_group_arn = aws_lb_target_group.router[0].arn
  }
}
