# GraalVM Native Image

The native and Flyway artifacts include automatic Native Image configuration.
A normal Maven dependency on `com.levyks:trixdb-jdbc` enables the embedded
JDBC driver. Add `com.levyks:trixdb-flyway` when using Flyway. No TrixDB
configuration or Micronaut integration dependency is required.

Native Image embeds only the JNI library for the build target. The supported
packaged targets are Windows x64, Linux x64 and Linux arm64. The Windows x86
library remains available to ordinary JVMs. The executable loads the JNI
library from a private temporary directory, so the runtime needs a writable
temporary directory on a filesystem that permits native library loading.
Linux libraries require a compatible glibc environment. A native executable
and its JNI library must match the target architecture and OS.

The bundled hosted features register JNI error construction, initialize the
generated loader at runtime, and register Flyway configuration beans and its
version resource. Native Image handles the JDBC and Flyway service providers.
The Graal SDK dependency is provided at build time and is not a JVM runtime
dependency. Application migrations remain application resources. Place them
in a filesystem location or include them using the application's normal
resource configuration.

## Qualification

The `native-image-smoke` project exercises JDBC service discovery, prepared
CRUD, SQL errors, both listeners, file reopen and a Flyway migration. It
requires GraalVM with `native-image` and a supported native C toolchain.
Build the release artifacts into an isolated Maven repository first, or
resolve the released artifacts normally. Run the executable with a new,
disposable database path and the absolute path to the project's
`migrations` directory. For example, on Windows in a Developer Command
Prompt, from that project directory

```bat
mvn compile dependency:build-classpath -Dmdep.outputFile=target/classpath.txt
```

Then use the classpath from `target/classpath.txt` together with
`target/classes` to build `Smoke` using `native-image --no-fallback -cp
<classpath> Smoke`. Supply the two paths when running the executable.
The smoke fixture uses a filesystem migration to avoid adding application
resource configuration to the library.
