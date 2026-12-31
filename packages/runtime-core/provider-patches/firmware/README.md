# Rebuild the Apple Silicon VM firmware

The release uses Linux 6.18.60 and libkrunfw 5.5.0 from
`cb2901f882a30f923da88e8310006d3ea5a71f79`. The build applies the 56
numbered patches in byte order, runs `olddefconfig` from the upstream
ARM64 configuration, builds `Image` with GCC 11 and runs the upstream
`bin2cbundle.py` with its Darwin layout. Apple Clang builds the ABI 5
wrapper from the resulting C file.

## Build on Ubuntu 24.04 x86_64

Extract the release's `hack-native-sources.tar` into an empty directory.
From its root, verify the manifest and build into a new directory.

```sh
sha256sum --check SHA256SUMS
bash firmware/build-linux.sh "$PWD/output"
cmp firmware/kernel.config output/kernel.config
```

From a Hack checkout, start in `packages/runtime-core/provider-patches`
and run just the build command. It downloads the two source archives
when absent. The release tar already includes them. Both paths check
the source hashes, patch list, effective configuration, image and C output.

Use a writable `TMPDIR` without spaces and with several GiB free.
Set `FIRMWARE_JOBS` to adjust parallelism (default 4). The build uses
Bash, coreutils, curl, dpkg-deb, findutils, gzip, patch, Python 3,
tar, xz and the standard Ubuntu runtime libraries. It downloads the
packages in `tools.lock` from the Ubuntu archive, verifies each SHA-256
and extracts them in scratch space without installing them on the host.
The host libraries and utilities still matter. If a download or digest
fails, stop and check the toolchain before changing a pin.

## Link on Apple Silicon

Copy `output/kernel.c` and `output/kernel.config` together to an Apple
Silicon Mac with Xcode. Use the same release sources. From their root,
with the two files in `output`, run the following commands.

```sh
bash firmware/build-macos.sh "$PWD/output" "$PWD/libkrunfw.5.dylib"
otool -D libkrunfw.5.dylib
nm -gU libkrunfw.5.dylib | grep _krunfw_get_kernel
codesign --verify --strict libkrunfw.5.dylib
```

The script verifies both inputs before compilation. It sets a macOS 11
deployment target and the library ID `@rpath/libkrunfw.5.dylib`.
The linker creates a local ad hoc signature. Release signing and
notarization happen separately and change the full file digest.

## Compare the outputs

| Item | SHA-256 |
| --- | --- |
| Effective kernel.config | `30b5a9433e54fd7aaa4fb06948bee4fbb886fdfdda52f212317022cb4f15e7b0` |
| ARM64 Image | `fc49b408f8049c62ca7d680cda1cdabfff5136d38d817465a0594d47573704d7` |
| Darwin kernel.c | `55621c47bd15e0738239aff0c22013cf4d9bc2b5079303e893166ef83223d835` |
| Mach-O kernel section | `ff2ff90bf2a391f6af0e71e7f9aa80212ba707c759071ec2cdedc0dded803be9` |

The last row covers the complete `__DATA,__data` section, including
the generator's padding and trailing zero. Compare it with the reviewed
digest in `scripts/lib/vmm-firmware.ts` at the release commit. The same
check runs against the packaged library after distribution signing.
The raw image and the padded section have different digests. A match
does not verify the signature or show that a VM booted.
