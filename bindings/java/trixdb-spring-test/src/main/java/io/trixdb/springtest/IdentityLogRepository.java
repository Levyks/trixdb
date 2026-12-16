package io.trixdb.springtest;

import org.springframework.data.jpa.repository.JpaRepository;

public interface IdentityLogRepository extends JpaRepository<IdentityLog, Long> {
}
