const RECIPE_API = 1;
// recab, two system roots so that a change can be undone. recab writes its start-up
// service itself (`recab copy`, `recab update`), so no package has it.
//
// PACKAGE.version and the url and sha256 of SOURCES are filled in by whoever makes a
// system or publishes an update. Recipe starts nothing to install this.
const NEEDS = #{
    outputs: #{ system: "directory" },
    network: ["github.com:443", "release-assets.githubusercontent.com:443", "objects.githubusercontent.com:443"],
    network_max_bytes: 33554432,
};

const ABOUT = #{
    kind: "system",
    part_of_system: true,
    category: "utilities",
    details: "recab keeps two copies of the system, so that a change can be tried in one and undone by starting the other.",
    homepage: "https://github.com/LevitateOS/recab",
    license: "MIT OR Apache-2.0",
};

const PACKAGE = #{ name: "recab", version: "0.0.0", description: "Two roots, so that a change can be undone" };

const SOURCES = #{
    program: #{
        url: "https://github.com/LevitateOS/prebuilt/releases/download/unfilled/recab.tar.gz",
        sha256: "0000000000000000000000000000000000000000000000000000000000000000",
        strip: false,
    },
};

const FILES = [
    ["usr/bin/recab", "usr/bin/recab", 0o755],
    ["usr/share/licenses/recab/LICENSE-MIT", "usr/share/licenses/recab/LICENSE-MIT", 0o644],
    ["usr/share/licenses/recab/LICENSE-APACHE", "usr/share/licenses/recab/LICENSE-APACHE", 0o644],
    ["usr/share/licenses/recab/THIRD-PARTY-LICENSES.txt", "usr/share/licenses/recab/THIRD-PARTY-LICENSES.txt", 0o644],
];
