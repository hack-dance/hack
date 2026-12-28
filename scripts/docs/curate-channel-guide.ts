/** Update examples in generated views. The .40 source still pointed at .39. */
export function curateChannelGuide(
  slug: string,
  source: string,
  revision: string
): string {
  switch (slug) {
    case "guides/prereleases":
      return source
        .replaceAll("the .39 manager", "the .40 manager")
        .replace("install .39.", "install .40.")
        .replace("The .39 Linux archives", "The .40 Linux archives")
        .replaceAll(".39 Apple Silicon", ".40 Apple Silicon")
        .replace("for preview .39", "for preview .40")
        .replace(
          "prerelease_version=5.0.0-next.39",
          "prerelease_version=5.0.0-next.40"
        )
        .replace(
          "source_revision=e98db4077924976096452b637573dc5fc2f523ee",
          `source_revision=${revision}`
        );
    case "native/install":
      return source
        .replaceAll("5.0.0-next.39", "5.0.0-next.40")
        .replace("With both the .39 manager", "With both the .40 manager")
        .replace(
          "the .39 manager (install receipt v3)",
          "the .39 or .40 manager (install receipt v3)"
        )
        .replace("The .39 bundle includes", "Bundles starting with .39 include")
        .replace("The .39\nmanager", "The .40\nmanager")
        .replace("the verified .39 manager", "the verified .40 manager");
    case "native/try-it":
      return source
        .replaceAll("5.0.0-next.39", "5.0.0-next.40")
        .replace("With the .39 manager", "With the .40 manager")
        .replace(
          "The native backend needs its virtual machine software set up in its selected\nhome. Use the same frontend for setup and project commands:",
          "The shared pool and local image builds need setup. An eligible Direct VM\nproject with prebuilt images can skip pool setup. Review source access and\nHTTPS routing before you start. For setup, use the same launcher as the project."
        )
        .replace(
          "Noninteractive `up` refuses until setup is complete. Interactive `up` can offer\nsetup, ask for download consent, and continue after success. See the",
          "When setup is required, noninteractive `up` refuses until you complete it.\nInteractive `up` can ask for download consent and continue after setup. See the"
        );
    case "native/overview":
      return source
        .replace("v5.0.0-next.39", "v5.0.0-next.40")
        .replace(
          "- Setup-free first use. Run `hack native setup` once per installed version;\n  interactive `hack up` can offer it.",
          "- Setup-free pool use and local image builds. Run `hack native setup` for\n  these workloads. Interactive `hack up` can offer it."
        )
        .replace(
          "A native trial requires a supported Mac, supported workload features and a\nseparately prepared runtime.",
          "Check the workload on a supported Mac. For eligible Direct VM projects with\nprebuilt images, the runtime can be ready without shared pool setup. Check\nsource access and HTTPS routing separately."
        );
    default:
      return source;
  }
}
