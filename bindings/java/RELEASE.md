# Maven release assembly

The Maven coordinates are `io.trixdb:trixdb-jdbc` and its transitive
`io.trixdb:trixdb-native` dependency. The parent POM is also required.
The current version is `0.1.0-SNAPSHOT`. Select a release version before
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
mvn -B -Prelease-artifacts -pl trixdb-jdbc,trixdb-flyway,trixdb-migrations -am install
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
separator. Repeat with a matching 32-bit or 64-bit JDK 21 on Windows and
matching x64 or arm64 JDK 21 on Linux. OpenJDK removed its Windows 32-bit
port after JDK 21, so use a distributor that supplies JDK 21 x86, such as
BellSoft Liberica.

Maven Central publication additionally requires ownership of the group ID,
release credentials, signatures, and a non-snapshot version. Review
third-party license notices and native library dependencies for each
platform before publication. The Windows JNI libraries import the Microsoft
Visual C++ runtime, so install the matching x86 or x64 redistributable.
Linux libraries target glibc.
