# Make builds

`why` and `headers` work on any CMake Makefiles build after it has been
built once. buildwhy doesn't run make for this: `make -n` can't see changed
headers in CMake's makefiles, because CMake only loads header dependencies
during a real build. Instead buildwhy reads `build.make`, `flags.make`,
`link.txt` and the compiler's `.d` files (or `depend.make` on older CMake) and
compares file times the way make does.

Make doesn't log how long each step took, so for `time` (and for the time
estimates in the other reports) let buildwhy record them. It runs as a
compiler and linker launcher and writes `.buildwhy_log` in the build
directory:

```sh
cmake -G "Unix Makefiles" -B build \
  -DCMAKE_C_COMPILER_LAUNCHER="buildwhy;record" \
  -DCMAKE_CXX_COMPILER_LAUNCHER="buildwhy;record" \
  -DCMAKE_C_LINKER_LAUNCHER="buildwhy;record" \
  -DCMAKE_CXX_LINKER_LAUNCHER="buildwhy;record"
make -C build -j8
buildwhy time -C build
```

With presets, put the launchers in `cacheVariables` of your configure
preset (or in a preset of your own in `CMakeUserPresets.json`). `buildwhy`
has to be on the `PATH` of the build, or give its full path:

```json
{
  "version": 3,
  "configurePresets": [
    {
      "name": "dev-timing",
      "inherits": "dev",
      "cacheVariables": {
        "CMAKE_C_COMPILER_LAUNCHER": "buildwhy;record",
        "CMAKE_CXX_COMPILER_LAUNCHER": "buildwhy;record",
        "CMAKE_C_LINKER_LAUNCHER": "buildwhy;record",
        "CMAKE_CXX_LINKER_LAUNCHER": "buildwhy;record"
      }
    }
  ]
}
```

```sh
cmake --preset dev-timing
cmake --build --preset dev-timing -j8   # or a build preset that points at it
buildwhy --preset dev-timing time
```

If you already use a launcher like ccache, put it after `record`:
`"buildwhy;record;ccache"`. The linker launcher needs CMake 3.21 or newer;
without it you still get compile times. Delete `.buildwhy_log` to start
over.
