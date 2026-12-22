# Maven release assembly

The Maven coordinates are `com.levyks:trixdb-jdbc` and its transitive
`com.levyks:trixdb-native` dependency. The parent POM is also required.
Use JDK 25 for the complete reactor including Micronaut 5 and Flyway 12.11.
The JDBC, native and Flyway modules still target Java 17.
The current version is `0.2.0-rc.1-SNAPSHOT`. Select a release version before
publishing and update the parent references and consumer version together.
The release profile attaches source and Javadoc JARs. It does not sign or
publish artifacts.

Generate Java bindings with the pinned BoltFFI 0.32.1 generator as described
in `BINDINGS.md`. Build matching ABI-3 JNI libraries for Windows x86 and
x64 and Linux x64 and arm64. The native build output must use the same
source revision as the generated bindings. Stage the four libraries from
`native/<rid>/` using Python 3.11 or newer.

```sh
python scripts/stage-release-native.py /absolute/path/to/artifacts
mvn -B -Prelease-artifacts -pl trixdb-micronaut -am install
python scripts/collect-maven-release.py /absolute/path/to/empty/maven-bundle
```

Run from `bindings/java`. The staging script checks the PE/ELF machine type
and records SHA-256 hashes in the native JAR. The release profile rejects
missing platforms. Generated Java sources are copied to the build directory
and the Windows x86 resource mapping is added to the copy. The pinned
generator currently omits that mapping. A change to its loader format must
be reviewed when upgrading BoltFFI.

The collection script verifies the JNI resource hashes and copies the POMs,
main JARs, source JARs and Javadocs into the specified empty directory.
The resulting files are local release inputs for a later publication process.

For a local build of one platform, name it with `--only` when staging and
collecting. Such a bundle must not be published as the universal release. It
also holds `trixdb-<version>-<rid>.jar`, the driver, bindings and library in one
file. Build the matching JNI library with the `listeners` feature first. The
local Maven repository can be supplied to consumers with
`-Dmaven.repo.local=<repository>`.

```powershell
python -B scripts/stage-release-native.py --only win-x64 C:/path/to/artifacts
python -B scripts/stage-maven-version.py 0.1.1 C:/path/to/new-release-tree
# Run from new-release-tree/bindings/java
mvn -B -Dmaven.test.skip=true -Dmaven.repo.local=C:/path/to/local-repository `
  -Dtrixdb.native.resources=C:/path/to/new-release-tree/bindings/java/trixdb-native/target/release-native `
  -pl trixdb-micronaut -am install
python -B scripts/collect-maven-release.py --only win-x64 C:/path/to/jars
```

The input library belongs at `native/<rid>/` beneath the artifact root, here
`native/win-x64/trixdb_ffi_jni.dll`. See
[Java network listeners](LISTENERS.md) for usage and security
considerations. The local build skips test execution and creates
unsigned artifacts only.

To build a fixed release version without changing development POMs, create
an isolated tree after staging the native libraries:

```sh
python scripts/stage-maven-version.py 0.1.0 /absolute/path/to/new-release-tree
```

Run the Maven release build and collection commands from that tree's
`bindings/java` directory. The staging script copies the selected modules,
generated bindings, native resources and shared test fixture.

For an isolated consumer check, install into a new local repository with
`-Dmaven.repo.local=/absolute/path/to/repository` on both Maven commands.
Build `release-consumer` separately with `package
org.apache.maven.plugins:maven-dependency-plugin:3.8.1:build-classpath
-Dmdep.outputFile=target/classpath.txt`, then run `ReleaseConsumer` with
`target/classes` and the generated classpath. Use the platform's classpath
separator. The minimum Java version is 17. Repeat with matching Windows x86/x64 and
Linux x64/arm64 JVMs. OpenJDK removed its Windows 32-bit port after Java 21,
so use a distributor such as BellSoft Liberica 21 for Windows x86.

Maven Central publication additionally requires ownership of the group ID,
release credentials, signatures, and a non-snapshot version. Review
third-party license notices and native library dependencies for each
platform before publication. The Windows JNI libraries import the Microsoft
Visual C++ runtime, so install the matching x86 or x64 redistributable.
Linux libraries target glibc.

For GraalVM Native Image support and the standalone smoke project, see
[GRAALVM.md](GRAALVM.md).
