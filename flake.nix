{
  description = "FabricO11y Linux observability and durable telemetry custody";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    nixpkgs-26_11.url = "github:NixOS/nixpkgs/ddb397fda8b255035d717e1d2b9170f57a8edfc7";
    rust-overlay = {
      url = "github:oxalica/rust-overlay/f88aa8dea8f4136a0897fd7baddb3a07481f29f6";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, nixpkgs-26_11, rust-overlay, ... }:
    let
      system = "x86_64-linux";
      forRelease =
        nixpkgs: stateVersion:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          package = pkgs.callPackage ./packaging/nix/package.nix { };
          module = import ./packaging/nix/module.nix { inherit package; };
        in
        {
          inherit package module;
          app = {
            type = "app";
            program = "${package}/bin/fabric";
            meta.description = package.meta.description;
          };
          check =
            assert import ./packaging/nix/test-module-paths.nix {
              inherit module system stateVersion;
              lib = nixpkgs.lib;
            };
            import ./packaging/nix/test.nix { inherit pkgs module stateVersion; };
        };
      release26_05 = forRelease nixpkgs "26.05";
      release26_11 = forRelease nixpkgs-26_11 "26.11";
    in
    {
      packages.${system} = {
        default = release26_05.package;
        fabrico11y = release26_05.package;
        fabrico11y-26_05 = release26_05.package;
        fabrico11y-26_11 = release26_11.package;
      };

      apps.${system} = {
        default = release26_05.app;
        fabrico11y = release26_05.app;
        fabrico11y-26_05 = release26_05.app;
        fabrico11y-26_11 = release26_11.app;
      };

      nixosModules = {
        fabrico11y = release26_05.module;
        fabrico11y-26_05 = release26_05.module;
        fabrico11y-26_11 = release26_11.module;
      };

      checks.${system} = {
        nixos = release26_05.check;
        nixos-26_11 = release26_11.check;
      };
    };
}
