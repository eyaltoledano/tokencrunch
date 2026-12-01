class Tokencrunch < Formula
  desc "Fast Rust context optimizer, Code Mode MCP, offline Ettin-17M ONNX reranker, and cache-aware proxy for AI coding agents"
  homepage "https://github.com/eyaltoledano/tokencrunch"
  version "1.0.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/eyaltoledano/tokencrunch/releases/download/v#{version}/tokencrunch-darwin-arm64"
      sha256 "REPLACE_WITH_DARWIN_ARM64_SHA256"
    end
    on_intel do
      url "https://github.com/eyaltoledano/tokencrunch/releases/download/v#{version}/tokencrunch-darwin-x64"
      sha256 "REPLACE_WITH_DARWIN_X64_SHA256"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/eyaltoledano/tokencrunch/releases/download/v#{version}/tokencrunch-linux-arm64"
      sha256 "REPLACE_WITH_LINUX_ARM64_SHA256"
    end
    on_intel do
      url "https://github.com/eyaltoledano/tokencrunch/releases/download/v#{version}/tokencrunch-linux-x64"
      sha256 "REPLACE_WITH_LINUX_X64_SHA256"
    end
  end

  def install
    bin_file = Dir["tokencrunch-*"].first
    bin.install bin_file => "tokencrunch"
  end

  def caveats
    <<~EOS
      Quickstart (100% offline, $0):
        tokencrunch mode local
        tokencrunch install
        tokencrunch doctor
    EOS
  end

  test do
    assert_match "tokencrunch", shell_output("#{bin}/tokencrunch --version")
  end
end
