# frozen_string_literal: true

require "bundler/gem_tasks"
require "rake/testtask"
require "rb_sys/extensiontask"

Rake::TestTask.new(:test) do |t|
  t.libs << "test" << "lib"
  t.pattern = "test/**/*_test.rb"
end

GEMSPEC = Gem::Specification.load("pdfspine-rb.gemspec")

RbSys::ExtensionTask.new("pdfspine_rb", GEMSPEC) do |ext|
  ext.lib_dir = "lib/pdfspine"
end

task build: :compile
task default: %i[compile test]
