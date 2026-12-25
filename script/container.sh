#!/bin/sh
set -eu
case "$PLATFORM" in
  x86_64-linux-musl) arch=amd64; distro=alpine ;;
  aarch64-linux-musl) arch=arm64; distro=alpine ;;
  *) exit 2 ;;
esac
case "$ABI" in
  4.0) version=4.0 ;;
  *) exit 2 ;;
esac
docker run --rm --platform "linux/$arch" -v "$PWD:/src" -w /src -e PLATFORM -e ABI \
  -e CARGO_PROFILE_RELEASE_DEBUG=1 -e CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=off \
  "ruby:$version-$distro" sh -ec '
  ruby -e "abort unless RUBY_VERSION.start_with?(ENV.fetch(:ABI.to_s) + %q[.])"
  if [ "$1" = verify ]; then
    gem install --local --no-document ./*.gem
    ruby script/verify_native.rb
    exit
  fi
  apk add --no-cache build-base cargo rust clang-dev linux-headers
  export RUSTFLAGS="-C target-feature=-crt-static"
  bundle install
  bundle exec rake compile
  ruby script/native.rb split "$PLATFORM"
  bundle exec rake test
' sh "$1"
