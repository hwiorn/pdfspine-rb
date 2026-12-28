# frozen_string_literal: true

require "digest"
require "json"
require "net/http"
require_relative "native"

module Publisher
  def self.names(version)
    ["pdfspine-rb-#{version}.gem"] + Native::PLATFORMS.map { |platform| "pdfspine-rb-#{version}-#{platform}.gem" }
  end

  def self.remote(response)
    return {} if response.is_a?(Net::HTTPNotFound)

    response.value
    JSON.parse(response.body).to_h do |entry|
      suffix = entry.fetch("platform") == "ruby" ? "" : "-#{entry.fetch('platform')}"
      ["pdfspine-rb-#{entry.fetch('number')}#{suffix}.gem", entry.fetch("sha")]
    end
  end

  def self.pending(version, sums, remote)
    files = names(version)
    abort "unexpected package set" unless Dir["*.gem"].sort == files.sort
    files.reject do |file|
      digest = Digest::SHA256.file(file).hexdigest
      raise "checksum mismatch: #{file}" unless sums.fetch(file) == digest
      next false unless remote.key?(file)
      raise "RubyGems conflict: #{file}" unless remote.fetch(file) == digest

      true
    end
  end
end

if $PROGRAM_NAME == __FILE__
  version = ENV.fetch("RELEASE_TAG") { ENV.fetch("GITHUB_REF_NAME") }.delete_prefix("v")
  abort "invalid release version" unless version.match?(/\A\d+\.\d+\.\d+\z/)
  response = Net::HTTP.get_response(URI("https://rubygems.org/api/v1/versions/pdfspine-rb.json"))
  remote = Publisher.remote(response)
  sums = File.readlines("SHA256SUMS", chomp: true).to_h { |line| line.split("  ", 2).reverse }
  Publisher.pending(version, sums, remote).each do |file|
    system("gem", "push", file, "--host", "https://rubygems.org", exception: true)
  end
end
