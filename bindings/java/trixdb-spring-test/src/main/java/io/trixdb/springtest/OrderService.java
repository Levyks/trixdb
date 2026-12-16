package io.trixdb.springtest;

import org.springframework.stereotype.Service;
import org.springframework.transaction.annotation.Transactional;

import java.math.BigDecimal;

@Service
public class OrderService {
    private final ShopOrderRepository repository;

    public OrderService(ShopOrderRepository repository) {
        this.repository = repository;
    }

    @Transactional
    public ShopOrder createOrder(Long id, String customer, BigDecimal total, String status) {
        ShopOrder order = new ShopOrder(id, customer, total, status);
        order.addLine(new OrderLine(id * 10 + 1, "SKU-A", 2, total));
        return repository.saveAndFlush(order);
    }

    @Transactional
    public void createAndFail(Long id, String customer) {
        repository.saveAndFlush(new ShopOrder(id, customer, new BigDecimal("55.00"), "NEW"));
        throw new IllegalStateException("forced rollback");
    }

    @Transactional
    public ShopOrder lockAndUpdateStatus(Long id, String newStatus) {
        ShopOrder order = repository.findByIdForUpdate(id).orElseThrow();
        order.setStatus(newStatus);
        return repository.saveAndFlush(order);
    }
}
