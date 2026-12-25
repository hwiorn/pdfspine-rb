# frozen_string_literal: true

# Builds one-page PDFs whose Korean CID font has no /ToUnicode. The font is not embedded, so
# the fixtures carry no font data at all.
module Korea1Fixture
  DATA_DIR = File.expand_path("../../ext/omnia_pdf_native/data/adobe-korea1", __dir__)
  TEXT = "한글 추출똠AB"

  class << self
    def write(path, encoding:, text: TEXT, ordering: "Korea1", to_unicode: nil)
      File.binwrite(path, build(encoding: encoding, text: text, ordering: ordering, to_unicode: to_unicode))
      path
    end

    def build(encoding:, text: TEXT, ordering: "Korea1", to_unicode: nil)
      shown = "BT /F1 24 Tf 72 720 Td <#{codes(encoding, text).unpack1("H*")}> Tj ET"
      tounicode_entry = to_unicode ? " /ToUnicode 7 0 R" : ""
      objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R " \
        "/Resources << /Font << /F1 5 0 R >> >> >>",
        stream(shown),
        "<< /Type /Font /Subtype /Type0 /BaseFont /Fixture /Encoding /#{encoding} " \
        "/DescendantFonts [6 0 R]#{tounicode_entry} >>",
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /Fixture /DW 1000 " \
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (#{ordering}) /Supplement 2 >> >>"
      ]
      objects << stream(bfchar_cmap(codes(encoding, text), to_unicode)) if to_unicode
      assemble(objects)
    end

    private

    def codes(encoding, text)
      case encoding
      when /\AKSCms-UHC/ then text.encode("CP949").b
      when /\AKSC-EUC/ then text.encode("EUC-KR").b
      when /\AUniKS/ then text.encode("UTF-16BE").b
      when /\AIdentity/ then text.each_char.map { |char| cid(char) }.pack("n*")
      else raise ArgumentError, "unsupported fixture encoding: #{encoding}"
      end
    end

    def cid(char)
      code = char.ord
      cid_ranges.each do |low, high, first|
        return first + code - low if code.between?(low, high)
      end
      raise ArgumentError, "no Adobe-Korea1 CID for U+#{format("%04X", code)}"
    end

    def cid_ranges
      @cid_ranges ||= File.readlines(File.join(DATA_DIR, "UniKS-UTF16-H"), chomp: true).filter_map do |line|
        fields = line.split
        next unless fields.size.between?(2, 3) && fields.first.to_s.match?(/\A<\h{4}>\z/)

        low = fields.first.to_s[1, 4].to_i(16)
        high = fields.size == 3 ? fields[1].to_s[1, 4].to_i(16) : low
        [low, high, fields.last.to_i]
      end
    end

    def bfchar_cmap(shown, replacement)
      entries = shown.unpack("n*").zip(replacement.each_char).map do |code, char|
        format("<%04X> <%04X>", code, char.to_s.ord)
      end
      "begincmap\n#{entries.size} beginbfchar\n#{entries.join("\n")}\nendbfchar\nendcmap\n"
    end

    def stream(body)
      "<< /Length #{body.bytesize} >>\nstream\n#{body}\nendstream"
    end

    def assemble(objects)
      pdf = +"%PDF-1.6\n".b
      offsets = objects.each_with_index.map do |body, index|
        offset = pdf.bytesize
        pdf << "#{index + 1} 0 obj\n".b << body.b << "\nendobj\n".b
        offset
      end
      start = pdf.bytesize
      pdf << "xref\n0 #{objects.size + 1}\n0000000000 65535 f \n".b
      offsets.each { |offset| pdf << format("%010d 00000 n \n", offset).b }
      pdf << "trailer\n<< /Size #{objects.size + 1} /Root 1 0 R >>\nstartxref\n#{start}\n%%EOF\n".b
    end
  end
end
