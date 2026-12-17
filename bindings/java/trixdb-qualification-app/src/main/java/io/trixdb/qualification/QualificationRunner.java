package io.trixdb.qualification;

import org.springframework.boot.ApplicationArguments;
import org.springframework.boot.ApplicationRunner;
import org.springframework.stereotype.Component;

import java.util.concurrent.atomic.AtomicBoolean;

@Component
public class QualificationRunner implements ApplicationRunner {
    private final ItemRepository repository;
    private final AtomicBoolean completed = new AtomicBoolean();

    public QualificationRunner(ItemRepository repository) {
        this.repository = repository;
    }

    public boolean completed() {
        return completed.get();
    }

    @Override
    public void run(ApplicationArguments args) {
        long seeded = repository.count();
        if (seeded != 2L && seeded != 3L) {
            throw new IllegalStateException("Expected 2 or 3 migrated/persisted rows, found " + seeded);
        }
        var matches = repository.findByNameContainingOrderByIdAsc("seed");
        if (matches.size() != 2) {
            throw new IllegalStateException("Unexpected migrated query result: " + matches.size());
        }
        if (seeded == 2L) {
            repository.saveAndFlush(new Item(3L, "application"));
        }
        long total = repository.count();
        if (total != 3L) {
            throw new IllegalStateException("Expected 3 rows after save/reopen, found " + total);
        }
        completed.set(true);
        System.out.println("qualification-app=ok rows=" + total);
    }
}
