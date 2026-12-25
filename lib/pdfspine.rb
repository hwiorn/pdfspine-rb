# frozen_string_literal: true

require "json"
require_relative "pdfspine/version"
require "pdfspine/pdfspine_rb"

# Native Ruby bindings for the pdfspine PDF engine.
module Pdfspine
  class Error < StandardError
    attr_reader :code

    def initialize(message, code: nil)
      @code = code
      super(message)
    end
  end

  class << self
    def invoke(request)
      payload = request.is_a?(String) ? request : JSON.generate(request)
      JSON.parse(invoke_json(payload))
    end

    def capabilities
      call!("capabilities")
    end

    def extract_text(path, **options)
      call!("extract_text", options.merge("path" => path.to_s))
    end

    def extract_tables_raw(path, **options)
      call!("extract_tables_raw", options.merge("path" => path.to_s))
    end

    def analyze_raw(path, **options)
      call!("analyze_raw", options.merge("path" => path.to_s))
    end

    def render_page_png(path, **options)
      call!("render_page_png", options.merge("path" => path.to_s))
    end

    def export_retypeset(path, **options)
      call!("export_retypeset", options.merge("path" => path.to_s))
    end

    def export_appendix(path, **options)
      call!("export_appendix", options.merge("path" => path.to_s))
    end

    private

    def call!(operation, params = {})
      request = params.transform_keys(&:to_s).merge(
        "schema_version" => REQUEST_SCHEMA_VERSION,
        "operation" => operation
      )
      response = invoke(request)
      return response.fetch("data") if response["ok"] == true

      err = response["error"] || {}
      raise Error.new(err["message"] || "pdfspine operation failed", code: err["code"])
    end
  end
end
