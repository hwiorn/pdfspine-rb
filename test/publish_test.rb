# frozen_string_literal: true

require "minitest/autorun"
require "net/http"
require_relative "../script/publish"

class PublishTest < Minitest::Test
  def test_remote_returns_empty_hash_on_404
    response = Net::HTTPNotFound.new("1.1", "404", "Not Found")
    assert_equal({}, Publisher.remote(response))
  end

  def test_remote_parses_versions_on_200
    response = Net::HTTPOK.new("1.1", "200", "OK")
    body = JSON.generate([
      { "number" => "0.1.0", "platform" => "ruby", "sha" => "aaa" },
      { "number" => "0.1.0", "platform" => "arm64-darwin", "sha" => "bbb" }
    ])
    response.instance_variable_set(:@body, body)
    response.instance_variable_set(:@read, true)

    assert_equal(
      {
        "pdfspine-rb-0.1.0.gem" => "aaa",
        "pdfspine-rb-0.1.0-arm64-darwin.gem" => "bbb"
      },
      Publisher.remote(response)
    )
  end

  def test_remote_raises_on_server_error
    response = Net::HTTPInternalServerError.new("1.1", "500", "Internal Server Error")
    assert_raises(Net::HTTPFatalError) { Publisher.remote(response) }
  end
end
