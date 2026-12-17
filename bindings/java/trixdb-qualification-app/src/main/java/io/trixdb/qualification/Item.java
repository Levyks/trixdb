package io.trixdb.qualification;

import jakarta.persistence.Column;
import jakarta.persistence.Entity;
import jakarta.persistence.Id;
import jakarta.persistence.Table;

@Entity
@Table(name = "qualification_items")
public class Item {
    @Id
    private Long id;

    @Column(name = "name", nullable = false, length = 64)
    private String name;

    protected Item() {}

    public Item(Long id, String name) {
        this.id = id;
        this.name = name;
    }

    public Long getId() {
        return id;
    }

    public String getName() {
        return name;
    }
}
