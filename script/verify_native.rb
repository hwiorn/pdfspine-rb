# frozen_string_literal: true

require "pdfspine"

spec = Gem.loaded_specs.fetch("pdfspine-rb")
abort "version mismatch" unless Pdfspine.native_version == Pdfspine::VERSION && spec.version.to_s == Pdfspine::VERSION
abort "expected precompiled gem" unless spec.extensions.empty?
caps = Pdfspine.capabilities
abort "unexpected gem" unless caps["gem"] == "pdfspine-rb"
puts "pdfspine-rb verified: #{caps['operations'].join(', ')}"
