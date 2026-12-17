package io.trixdb.springtest;

import jakarta.persistence.Column;
import jakarta.persistence.Entity;
import jakarta.persistence.GeneratedValue;
import jakarta.persistence.GenerationType;
import jakarta.persistence.Id;
import jakarta.persistence.Table;

/**
 * Reproducer entity for engine request #4 (Oracle identity generated keys).
 * It intentionally uses GenerationType.IDENTITY with no sequence fallback.
 */
@Entity
@Table(name = "identity_logs")
public class IdentityLog {
    @Id
    @GeneratedValue(strategy = GenerationType.IDENTITY)
    private Long id;

    @Column(name = "event_type", nullable = false, length = 32)
    private String eventType;

    protected IdentityLog() {}

    public IdentityLog(String eventType) {
        this.eventType = eventType;
    }

    public Long getId() { return id; }
    public String getEventType() { return eventType; }
}
