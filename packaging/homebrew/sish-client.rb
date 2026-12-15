cask "sish-client" do
  version "0.2.0"
  sha256 :no_check # Replace with SHA-256 of sish-client-macos-arm64.dmg from SHA256SUMS.txt

  url "https://github.com/marknefedov/sish-client/releases/download/v#{version}/sish-client-macos-arm64.dmg"
  name "sish-client"
  desc "Native GPUI + russh menubar daemon for managing sish SSH reverse tunnels"
  homepage "https://github.com/marknefedov/sish-client"

  livecheck do
    url :url
    strategy :github_latest
  end

  auto_updates true
  depends_on macos: ">= :sonoma"
  depends_on arch: :arm64

  app "sish-client.app"

  zap trash: [
    "~/Library/Application Support/sish-client",
    "~/Library/Preferences/com.marknefedov.sish-client.plist",
    "~/Library/Caches/com.marknefedov.sish-client",
  ]
end
