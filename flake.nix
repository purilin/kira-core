{
  description = "Kira Core development environment and chatd package";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/478c8314389ef60a6286b825d8ab363ab62f73bd";

  outputs = { nixpkgs, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forSystems = nixpkgs.lib.genAttrs systems;
    in {
      packages = forSystems (system:
        let pkgs = import nixpkgs { inherit system; };
        in {
          default = pkgs.rustPlatform.buildRustPackage {
            pname = "chatd";
            version = "0.1.0";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = [ pkgs.pkg-config pkgs.cmake pkgs.makeWrapper ];
            postFixup = ''
              wrapProgram "$out/bin/chatd" --prefix PATH : ${pkgs.lib.makeBinPath [ pkgs.poppler-utils pkgs.unzip ]}
            '';
            meta.mainProgram = "chatd";
          };
        });

      devShells = forSystems (system:
        let pkgs = import nixpkgs { inherit system; };
        in {
          default = pkgs.mkShell {
            packages = with pkgs; [ cargo rustc rustfmt clippy pkg-config cmake poppler-utils unzip ];
          };
        });
    };
}
