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
