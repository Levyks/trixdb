# MySQL 8.4 corpus: spatial domains, SRIDs, constructors, predicates and indexes.

-- case: spatial_point_roundtrip
-- setup: CREATE TABLE sp_point (g POINT)
-- setup: INSERT INTO sp_point VALUES (ST_GeomFromText('POINT(1 2)'))
SELECT ST_AsText(g), ST_X(g), ST_Y(g) FROM sp_point
-- differential
-- end

-- case: spatial_linestring_length
SELECT ST_Length(ST_GeomFromText('LINESTRING(0 0,3 4)'))
-- differential
-- end

-- case: spatial_polygon_area
SELECT ST_Area(ST_GeomFromText('POLYGON((0 0,4 0,4 3,0 0))'))
-- differential
-- end

-- case: spatial_srid_roundtrip
SELECT ST_SRID(ST_GeomFromText('POINT(1 2)', 4326)), ST_SRID(ST_SetSRID(ST_GeomFromText('POINT(1 2)'), 4326))
-- differential
-- end

-- case: spatial_distance
SELECT ST_Distance(ST_GeomFromText('POINT(0 0)'), ST_GeomFromText('POINT(3 4)'))
-- differential
-- end

-- case: spatial_predicates_intersects_contains
SELECT ST_Intersects(ST_GeomFromText('POINT(1 1)'), ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))')), ST_Contains(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), ST_GeomFromText('POINT(1 1)'))
-- differential
-- end

-- case: spatial_invalid_wkt_rejected
SELECT ST_GeomFromText('POINT(1)')
-- differential
-- end

-- case: spatial_mixed_srid_error
SELECT ST_Distance(ST_GeomFromText('POINT(0 0)', 4326), ST_GeomFromText('POINT(1 1)', 0))
-- differential
-- end

-- case: spatial_index_create_and_query
-- setup: CREATE TABLE sp_idx (id INT PRIMARY KEY, g POINT NOT NULL, SPATIAL INDEX sp_g (g))
-- setup: INSERT INTO sp_idx VALUES (1, ST_GeomFromText('POINT(1 1)'))
SELECT ST_AsText(g) FROM sp_idx WHERE ST_Contains(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), g)
-- differential
-- end

-- case: spatial_geometry_type_column
-- setup: CREATE TABLE sp_geom (id INT, g GEOMETRY)
SELECT COUNT(*) FROM sp_geom
-- differential
-- end

-- case: spatial_as_geojson
SELECT ST_AsGeoJSON(ST_GeomFromText('POINT(1 2)'))
-- differential
-- end

-- case: spatial_geometrycollection_count
SELECT ST_NumGeometries(ST_GeomFromText('GEOMETRYCOLLECTION(POINT(0 0),LINESTRING(0 0,1 1))'))
-- differential
-- end

-- case: spatial_buffer
SELECT ST_AsText(ST_Buffer(ST_GeomFromText('POINT(0 0)'), 1))
-- differential
-- end

-- case: spatial_invalid_coordinate_range
SELECT ST_GeomFromText('POINT(200 0)', 4326)
-- differential
-- end
