package io.trixdb.qualification;

import org.springframework.boot.SpringApplication;
import org.springframework.boot.autoconfigure.SpringBootApplication;
import org.springframework.context.ConfigurableApplicationContext;

@SpringBootApplication
public class QualificationApplication {
    public static void main(String[] args) {
        try (ConfigurableApplicationContext context = SpringApplication.run(QualificationApplication.class, args)) {
            QualificationRunner runner = context.getBean(QualificationRunner.class);
            if (!runner.completed()) {
                throw new IllegalStateException("Qualification runner did not complete");
            }
        }
    }
}
