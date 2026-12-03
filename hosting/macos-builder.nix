{ nixRuntime, imageTag, pkgs ? (builtins.getFlake "path:${toString ../.}").inputs.nixpkgs.legacyPackages.aarch64-linux }:
let
  filesystem = pkgs.buildEnv {
    name = "control-builder-tools";
    paths = [ (builtins.storePath nixRuntime) pkgs.busybox pkgs.cacert ];
    pathsToLink = [ "/bin" "/etc/ssl/certs" ];
  };
in
pkgs.dockerTools.buildLayeredImage {
  name = "control-nix-builder";
  tag = imageTag;
  contents = [ filesystem ];
  includeNixDB = true;
  extraCommands = ''
    mkdir -p etc/nix tmp
    chmod 1777 tmp
    printf 'root:x:0:0:root:/root:/bin/sh\n' > etc/passwd
    printf 'root:x:0:\n' > etc/group
    cat > etc/nix/nix.conf <<'CONF'
    sandbox = false
    build-users-group =
    accept-flake-config = false
    require-sigs = true
    auto-optimise-store = true
    compress-build-log = true
    CONF
  '';
  config = {
    Env = [
      "PATH=/bin"
      "SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt"
      "NIX_SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt"
    ];
    Cmd = [ "/bin/sh" ];
  };
}
