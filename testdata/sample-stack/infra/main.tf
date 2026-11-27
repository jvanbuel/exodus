terraform {
  required_providers {
    aws = {
      source = "hashicorp/aws"
    }
  }
}

provider "aws" {
  region = "eu-west-1"
}

resource "aws_s3_bucket" "assets" {
  bucket = "acme-shop-assets"
}

resource "aws_instance" "web" {
  ami           = "ami-0123456789"
  instance_type = "t3.small"
}

resource "aws_db_instance" "main" {
  engine         = "postgres"
  instance_class = "db.t3.micro"
}

resource "aws_eks_cluster" "k8s" {
  name = "shop"
}

resource "aws_route53_zone" "main" {
  name = "acme.example"
}

resource "aws_glue_job" "etl" {
  name = "etl"
}

resource "aws_route53_record" "apex" {
  zone_id = aws_route53_zone.main.zone_id
  name    = "acme.example"
  type    = "A"
  ttl     = 300
  records = ["203.0.113.10"]
}

resource "aws_route53_record" "www" {
  zone_id = aws_route53_zone.main.zone_id
  name    = "www.${aws_route53_zone.main.name}"
  type    = "CNAME"
  ttl     = 300
  records = ["acme.example"]
}

resource "aws_route53_record" "mx" {
  zone_id = aws_route53_zone.main.zone_id
  name    = "acme.example"
  type    = "MX"
  ttl     = 3600
  records = [
    "10 mx1.mail.example",
    "20 mx2.mail.example",
  ]
}

resource "aws_route53_record" "spf" {
  zone_id = aws_route53_zone.main.zone_id
  name    = "acme.example"
  type    = "TXT"
  ttl     = 3600
  records = ["v=spf1 include:_spf.mail.example ~all"]
}

resource "aws_route53_record" "cdn" {
  zone_id = aws_route53_zone.main.zone_id
  name    = "cdn"
  type    = "A"

  alias {
    name                   = "d111111abcdef8.cloudfront.net"
    zone_id                = "Z2FDTNDATAQYW2"
    evaluate_target_health = false
  }
}

resource "aws_route53_record" "api" {
  zone_id = aws_route53_zone.main.zone_id
  name    = "api"
  type    = "A"
  ttl     = 300
  records = [aws_instance.web.public_ip]
}
