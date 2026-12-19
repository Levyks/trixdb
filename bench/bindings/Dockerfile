FROM mcr.microsoft.com/dotnet/sdk:10.0@sha256:75e4e163eab3277548a21815b44d3ac4aef3ecfd86150ab7543ba9074555dc2e AS net
FROM eclipse-temurin:21-jdk-jammy@sha256:22f88be5b263ffcbe2e2d70eeea13478a6010736146194f0bfb7f68d91d5bbf1 AS java
FROM rust:1-bookworm@sha256:e8e9a26557403bec5a37ba8b0a3f02ce0992f984ade7dee820071ab418a86b85
COPY --from=net /usr/share/dotnet /usr/share/dotnet
COPY --from=java /opt/java/openjdk /opt/java/openjdk
ENV JAVA_HOME=/opt/java/openjdk DOTNET_ROOT=/usr/share/dotnet PATH=/opt/java/openjdk/bin:/usr/share/dotnet:$PATH
RUN apt-get update && apt-get install -y --no-install-recommends maven python3 libicu-dev libssl-dev && rm -rf /var/lib/apt/lists/*
WORKDIR /work
