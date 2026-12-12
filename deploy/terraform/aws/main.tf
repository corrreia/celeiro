# celeiro on AWS: an Auto Scaling group of Debian 13 instances in a VPC of
# their own, behind an Application Load Balancer, with an S3 bucket and a
# KMS key reached through the instances' role.
#
# Neither celeiro nor workerd reads EC2 instance-profile credentials, so a
# timer on each node copies the role's credentials (IMDSv2) into the file
# AWS_CREDENTIALS_FILE names, which both reread when it changes.

locals {
  release_url = coalesce(var.release_url, "https://github.com/corrreia/celeiro/releases/download/v${var.celeiro_version}")
  azs         = slice(data.aws_availability_zones.up.names, 0, 2)
  creds_file  = "/etc/celeiro/aws-credentials"
}

data "aws_availability_zones" "up" {
  state = "available"
}

data "aws_ami" "debian" {
  most_recent = true
  owners      = ["136693071363"] # Debian
  filter {
    name   = "name"
    values = ["debian-13-${var.arch}-*"]
  }
}

# --- Network -------------------------------------------------------------

resource "aws_vpc" "this" {
  cidr_block           = var.vpc_cidr
  enable_dns_hostnames = true
  tags                 = { Name = var.name }
}

resource "aws_internet_gateway" "this" {
  vpc_id = aws_vpc.this.id
  tags   = { Name = var.name }
}

# Public subnets: nodes get public addresses for egress (no NAT gateway to
# pay for); their security group admits only the load balancer and peers.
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

resource "aws_security_group" "lb" {
  name   = "${var.name}-lb"
  vpc_id = aws_vpc.this.id
  ingress {
    from_port   = 80
    to_port     = 80
    protocol    = "tcp"
    cidr_blocks = ["0.0.0.0/0"]
  }
  ingress {
    from_port   = 443
    to_port     = 443
    protocol    = "tcp"
    cidr_blocks = ["0.0.0.0/0"]
  }
  egress {
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    cidr_blocks = [var.vpc_cidr]
  }
}

resource "aws_security_group" "node" {
  name   = "${var.name}-node"
  vpc_id = aws_vpc.this.id
  egress {
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    cidr_blocks = ["0.0.0.0/0"]
  }
}

resource "aws_vpc_security_group_ingress_rule" "router" {
  security_group_id            = aws_security_group.node.id
  referenced_security_group_id = aws_security_group.lb.id
  ip_protocol                  = "tcp"
  from_port                    = 8080
  to_port                      = 8080
}

resource "aws_vpc_security_group_ingress_rule" "ops_lb" {
  security_group_id            = aws_security_group.node.id
  referenced_security_group_id = aws_security_group.lb.id
  ip_protocol                  = "tcp"
  from_port                    = 8081
  to_port                      = 8081
}

resource "aws_vpc_security_group_ingress_rule" "ops" {
  for_each          = toset(var.ops_cidrs)
  security_group_id = aws_security_group.node.id
  cidr_ipv4         = each.value
  ip_protocol       = "tcp"
  from_port         = 8081
  to_port           = 8081
}

resource "aws_vpc_security_group_ingress_rule" "cluster" {
  security_group_id            = aws_security_group.node.id
  referenced_security_group_id = aws_security_group.node.id
  ip_protocol                  = "tcp"
  from_port                    = 7400
  to_port                      = 7401
}

resource "aws_vpc_security_group_ingress_rule" "ssh" {
  for_each          = toset(var.ssh_cidrs)
  security_group_id = aws_security_group.node.id
  cidr_ipv4         = each.value
  ip_protocol       = "tcp"
  from_port         = 22
  to_port           = 22
}

# --- Bucket and key ------------------------------------------------------

resource "aws_s3_bucket" "this" {
  bucket = var.bucket_name
}

resource "aws_s3_bucket_public_access_block" "this" {
  bucket                  = aws_s3_bucket.this.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_kms_key" "this" {
  description         = "${var.name}: seals workers' secrets"
  enable_key_rotation = true
}

resource "aws_kms_alias" "this" {
  name          = "alias/${var.name}"
  target_key_id = aws_kms_key.this.key_id
}

# --- Identity ------------------------------------------------------------

resource "aws_iam_role" "node" {
  name = "${var.name}-node"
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
      { Effect = "Allow", Action = ["s3:ListBucket"], Resource = aws_s3_bucket.this.arn },
      { Effect = "Allow", Action = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"], Resource = "${aws_s3_bucket.this.arn}/*" },
      { Effect = "Allow", Action = ["kms:Encrypt", "kms:Decrypt"], Resource = aws_kms_key.this.arn },
    ]
  })
}

resource "aws_iam_instance_profile" "node" {
  name = "${var.name}-node"
  role = aws_iam_role.node.name
}

# --- Nodes ---------------------------------------------------------------

module "cloud_init" {
  source      = "../modules/cloud-init"
  release_url = local.release_url
  env = merge({
    CELEIRO_BUCKET          = "s3://${aws_s3_bucket.this.bucket}"
    AWS_REGION              = var.region
    AWS_CREDENTIALS_FILE    = local.creds_file
    CELEIRO_KMS             = "aws-kms://${var.region}/${aws_kms_key.this.key_id}"
    CELEIRO_TRUSTED_PROXIES = var.vpc_cidr
    # Long enough for the load balancer's health check to see 503.
    CELEIRO_DRAIN_SECONDS = "15"
  }, var.env)
  files = [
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
  ]
  unit_after   = ["celeiro-aws-credentials.service"]
  before_start = ["systemctl daemon-reload", "systemctl start celeiro-aws-credentials.service", "systemctl enable --now celeiro-aws-credentials.timer"]
}

resource "aws_launch_template" "node" {
  name_prefix   = "${var.name}-"
  image_id      = data.aws_ami.debian.id
  instance_type = var.instance_type
  key_name      = var.ssh_key_name
  user_data     = base64encode(module.cloud_init.user_data)

  iam_instance_profile {
    arn = aws_iam_instance_profile.node.arn
  }
  vpc_security_group_ids = [aws_security_group.node.id]
  metadata_options {
    http_tokens                 = "required"
    http_put_response_hop_limit = 1
  }
  block_device_mappings {
    device_name = data.aws_ami.debian.root_device_name
    ebs {
      volume_size = var.disk_gb
      volume_type = "gp3"
      encrypted   = true
    }
  }
  tag_specifications {
    resource_type = "instance"
    tags          = { Name = "${var.name}-node" }
  }
}

resource "aws_autoscaling_group" "node" {
  name                = var.name
  min_size            = var.node_count
  max_size            = var.node_count
  desired_capacity    = var.node_count
  vpc_zone_identifier = aws_subnet.public[*].id
  target_group_arns   = [aws_lb_target_group.router.arn]
  # EC2 checks, not the load balancer's: /readyz answers 503 until the first
  # deploy and while draining, and must not get a node replaced.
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
      min_healthy_percentage = floor(100 * (var.node_count - 1) / var.node_count)
      instance_warmup        = 90
    }
  }
}

# --- Load balancer -------------------------------------------------------

resource "aws_lb" "this" {
  name               = var.name
  load_balancer_type = "application"
  subnets            = aws_subnet.public[*].id
  security_groups    = [aws_security_group.lb.id]
  idle_timeout       = 3600 # WebSockets
}

resource "aws_lb_target_group" "router" {
  name                 = "${var.name}-router"
  vpc_id               = aws_vpc.this.id
  port                 = 8080
  protocol             = "HTTP"
  deregistration_delay = 15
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
  load_balancer_arn = aws_lb.this.arn
  port              = 80
  protocol          = "HTTP"
  default_action {
    type             = var.certificate_arn == null ? "forward" : "redirect"
    target_group_arn = var.certificate_arn == null ? aws_lb_target_group.router.arn : null
    dynamic "redirect" {
      for_each = var.certificate_arn == null ? [] : [1]
      content {
        port        = "443"
        protocol    = "HTTPS"
        status_code = "HTTP_301"
      }
    }
  }
}

resource "aws_lb_listener" "https" {
  count             = var.certificate_arn == null ? 0 : 1
  load_balancer_arn = aws_lb.this.arn
  port              = 443
  protocol          = "HTTPS"
  certificate_arn   = var.certificate_arn
  default_action {
    type             = "forward"
    target_group_arn = aws_lb_target_group.router.arn
  }
}
