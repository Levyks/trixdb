# fixture oracle corpus
-- case: one
SELECT 1 FROM DUAL
-- expect:
1
-- end

-- case: two
SELECT 2 FROM DUAL
-- expect:
2
-- end

-- case: feature
SELECT 3 FROM DUAL
-- expect:
3
-- end
