package io.trixdb.graal;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.Enumeration;
import org.flywaydb.core.extensibility.ConfigurationExtension;
import org.graalvm.nativeimage.hosted.Feature;
import org.graalvm.nativeimage.hosted.RuntimeReflection;
import org.graalvm.nativeimage.hosted.RuntimeResourceAccess;

/** Registers Flyway configuration beans copied through Jackson during configuration. */
public final class TrixFlywayImageFeature implements Feature {
    private static final String PLUGINS =
            "META-INF/services/org.flywaydb.core.extensibility.Plugin";

    @Override
    public void beforeAnalysis(BeforeAnalysisAccess access) {
        RuntimeResourceAccess.addResource(ConfigurationExtension.class.getModule(),
                "org/flywaydb/core/internal/version.txt");
        ClassLoader loader = TrixFlywayImageFeature.class.getClassLoader();
        try {
            Enumeration<URL> descriptors = loader.getResources(PLUGINS);
            while (descriptors.hasMoreElements()) {
                URL descriptor = descriptors.nextElement();
                try (BufferedReader reader = new BufferedReader(new InputStreamReader(
                        descriptor.openStream(), StandardCharsets.UTF_8))) {
                    for (String line; (line = reader.readLine()) != null;) {
                        String name = line.split("#", 2)[0].trim();
                        if (name.isEmpty()) continue;
                        Class<?> type = Class.forName(name, false, loader);
                        if (ConfigurationExtension.class.isAssignableFrom(type)) {
                            registerBean(type);
                        }
                    }
                }
            }
        } catch (IOException | ClassNotFoundException | LinkageError e) {
            throw new IllegalStateException("Cannot register Flyway configuration extensions", e);
        }
    }

    private static void registerBean(Class<?> type) {
        for (Class<?> current = type; current != Object.class; current = current.getSuperclass()) {
            RuntimeReflection.register(current);
            RuntimeReflection.register(current.getDeclaredConstructors());
            RuntimeReflection.register(current.getDeclaredMethods());
            RuntimeReflection.register(current.getDeclaredFields());
            for (Class<?> contract : current.getInterfaces()) {
                registerContract(contract);
            }
        }
    }

    private static void registerContract(Class<?> contract) {
        RuntimeReflection.register(contract);
        RuntimeReflection.register(contract.getDeclaredMethods());
        for (Class<?> parent : contract.getInterfaces()) {
            registerContract(parent);
        }
    }
}
