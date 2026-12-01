class Tokencrunch < Formula
  desc "Fast Rust context optimizer, Code Mode MCP, offline Ettin-17M ONNX reranker, and cache-aware proxy for AI coding agents"
  homepage "https://github.com/eyaltoledano/tokencrunch"
  version "1.0.0"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/eyaltoledano/tokencrunch/releases/download/v#{version}/tokencrunch-darwin-arm64"
      sha256 "933b480d237e0a7191a9082db48ba9b1a7a74a1501820bb06bc41317d258b65a"
    end
    on_intel do
      url "https://github.com/eyaltoledano/tokencrunch/releases/download/v#{version}/tokencrunch-darwin-x64"
      sha256 "57d3bac11b8c67a2d52bd96116fec0c967c3f9353f0f4c622c77b944f3a36c71"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/eyaltoledano/tokencrunch/releases/download/v#{version}/tokencrunch-linux-arm64"
      sha256 "c5ab5e993585576644542aff27e55795f34076f7778d3f7c69293054998160fd"
    end
    on_intel do
      url "https://github.com/eyaltoledano/tokencrunch/releases/download/v#{version}/tokencrunch-linux-x64"
      sha256 "88d5fbb60c6c7fec8aa05b091a242056d024f1d889aa7814c555cd95a7192605"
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
