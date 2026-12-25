# pdfspine-rb

Native Ruby bindings for the [pdfspine](https://github.com/VoldemortGin/pdfspine) PDF engine, built with `magnus` and `rb_sys`.

Includes Adobe-Korea1 CMap tables for Korean PDFs without ToUnicode maps, table extraction, raw layout analysis, page PNG rendering, retypeset export, and appendix export.

## Installation

Add to your `Gemfile`:

```ruby
gem "pdfspine-rb"
```

Or install directly:

```sh
gem install pdfspine-rb
```

## Usage

```ruby
require "pdfspine"

Pdfspine.capabilities

# Text extraction (including Adobe-Korea1 fonts without ToUnicode)
Pdfspine.extract_text("document.pdf")

# Table extraction, layout analysis, and rendering
Pdfspine.extract_tables_raw("document.pdf")
Pdfspine.analyze_raw("document.pdf")
Pdfspine.render_page_png("document.pdf", page: 1)

# Export operations
Pdfspine.export_retypeset("document.pdf", output_path: "out.pdf")
Pdfspine.export_appendix("document.pdf", output_path: "appendix.pdf")

# JSON protocol compatibility (omnia.pdf.native.request.v1 / response.v1)
Pdfspine.invoke({
  "schema_version" => Pdfspine::REQUEST_SCHEMA_VERSION,
  "operation" => "extract_text",
  "path" => "document.pdf"
})
```

## License

MIT License. Copyright (c) 2026 Tim Lee <hwiorn@gmail.com>.
