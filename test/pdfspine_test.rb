# frozen_string_literal: true

require "minitest/autorun"
require "tmpdir"
require "pdfspine"
require_relative "korea1_fixture"

class PdfspineTest < Minitest::Test
  def test_version_and_capabilities
    assert_equal Pdfspine::VERSION, Pdfspine.native_version
    caps = Pdfspine.capabilities
    assert_equal "pdfspine-rb", caps["gem"]
    assert_equal 1, caps["abi_version"]
    assert_equal true, caps["native_library_present"]
    %w[capabilities extract_text extract_tables_raw analyze_raw render_page_png export_retypeset export_appendix].each do |op|
      assert_includes caps["operations"], op
    end
  end

  def test_extract_text_korea1
    Dir.mktmpdir do |dir|
      path = Korea1Fixture.write(File.join(dir, "korea1.pdf"), encoding: "KSCms-UHC-H")
      data = Pdfspine.extract_text(path)
      text = data.fetch("pages").join.strip
      assert_equal Korea1Fixture::TEXT, text
    end
  end

  def test_invoke_json_protocol
    res = Pdfspine.invoke({
      "schema_version" => Pdfspine::REQUEST_SCHEMA_VERSION,
      "operation" => "capabilities"
    })
    assert_equal true, res["ok"]
    assert_equal Pdfspine::RESPONSE_SCHEMA_VERSION, res["schema_version"]

    err = Pdfspine.invoke({
      "schema_version" => Pdfspine::REQUEST_SCHEMA_VERSION,
      "operation" => "unknown_op"
    })
    assert_equal false, err["ok"]
    assert_equal "unsupported_operation", err.dig("error", "code")
  end

  def test_error_on_missing_file
    err = assert_raises(Pdfspine::Error) do
      Pdfspine.extract_text("/nonexistent/file.pdf")
    end
    refute_nil err.code
  end
end
