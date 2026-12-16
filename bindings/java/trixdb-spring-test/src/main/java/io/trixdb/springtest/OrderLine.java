package io.trixdb.springtest;

import jakarta.persistence.Column;
import jakarta.persistence.Entity;
import jakarta.persistence.FetchType;
import jakarta.persistence.Id;
import jakarta.persistence.JoinColumn;
import jakarta.persistence.ManyToOne;
import jakarta.persistence.Table;

import java.math.BigDecimal;

@Entity
@Table(name = "order_lines")
public class OrderLine {
    @Id
    private Long id;

    @ManyToOne(fetch = FetchType.LAZY, optional = false)
    @JoinColumn(name = "order_id", nullable = false)
    private ShopOrder order;

    @Column(name = "sku", nullable = false, length = 32)
    private String sku;

    @Column(name = "qty", nullable = false)
    private int qty;

    @Column(name = "unit_price", nullable = false, precision = 10, scale = 2)
    private BigDecimal unitPrice;

    protected OrderLine() {}

    public OrderLine(Long id, String sku, int qty, BigDecimal unitPrice) {
        this.id = id;
        this.sku = sku;
        this.qty = qty;
        this.unitPrice = unitPrice;
    }

    public Long getId() { return id; }
    public ShopOrder getOrder() { return order; }
    void setOrder(ShopOrder order) { this.order = order; }
    public String getSku() { return sku; }
    public int getQty() { return qty; }
    public BigDecimal getUnitPrice() { return unitPrice; }
}
