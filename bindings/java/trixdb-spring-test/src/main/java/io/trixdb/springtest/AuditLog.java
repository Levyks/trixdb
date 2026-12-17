package io.trixdb.springtest;

import jakarta.persistence.Column;
import jakarta.persistence.Entity;
import jakarta.persistence.GeneratedValue;
import jakarta.persistence.GenerationType;
import jakarta.persistence.Id;
import jakarta.persistence.SequenceGenerator;
import jakarta.persistence.Table;

@Entity
@Table(name = "audit_logs")
public class AuditLog {
    @Id
    @GeneratedValue(strategy = GenerationType.SEQUENCE, generator = "audit_seq")
    @SequenceGenerator(name = "audit_seq", sequenceName = "audit_log_seq", allocationSize = 1)
    private Long id;

    @Column(name = "event_type", nullable = false, length = 32)
    private String eventType;

    protected AuditLog() {}

    public AuditLog(String eventType) {
        this.eventType = eventType;
    }

    public Long getId() { return id; }
    public String getEventType() { return eventType; }
}
