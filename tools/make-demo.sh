#!/bin/sh
# Creates a demo SQLite database, a small shop (36 products, 800 customers, 50,000
# orders with their items and shipments, reviews), and a config file pointing at it, in the given
# directory (default: ./demo). CUSTOMERS=… ORDERS=… change the sizes (the browser
# build uses a small one).
set -e
D="${1:-demo}"; mkdir -p "$D"; D="$(cd "$D" && pwd)"
CUSTOMERS="${CUSTOMERS:-800}"; ORDERS="${ORDERS:-50000}"
rm -f "$D/shop.sqlite"
sqlite3 "$D/shop.sqlite" <<SQL
PRAGMA foreign_keys = ON;
CREATE TABLE categories (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, parent_id INTEGER REFERENCES categories(id));
CREATE TABLE suppliers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, country TEXT, email TEXT);
CREATE TABLE products (id INTEGER PRIMARY KEY, sku TEXT NOT NULL UNIQUE, name TEXT NOT NULL, category_id INTEGER NOT NULL REFERENCES categories(id), supplier_id INTEGER REFERENCES suppliers(id), price NUMERIC(10,2) NOT NULL CHECK (price > 0), stock INTEGER NOT NULL DEFAULT 0, active BOOLEAN NOT NULL DEFAULT 1, attributes TEXT, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
CREATE TABLE customers (id INTEGER PRIMARY KEY, email TEXT NOT NULL UNIQUE, name TEXT, country TEXT, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customers(id), status TEXT CHECK (status IN ('pending', 'paid', 'shipped', 'cancelled')), total NUMERIC(12,2) NOT NULL, currency TEXT NOT NULL DEFAULT 'EUR', notes TEXT, gift BOOLEAN, created_at TEXT NOT NULL);
CREATE TABLE order_items (order_id INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE, product_id INTEGER NOT NULL REFERENCES products(id), quantity INTEGER NOT NULL CHECK (quantity > 0), unit_price NUMERIC(10,2) NOT NULL, PRIMARY KEY (order_id, product_id));
CREATE TABLE reviews (id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL REFERENCES products(id), customer_id INTEGER NOT NULL REFERENCES customers(id), rating INTEGER NOT NULL CHECK (rating BETWEEN 1 AND 5), body TEXT, created_at TEXT NOT NULL);
-- Wide on purpose (38 columns): for scrolling sideways, hiding and pinning columns.
CREATE TABLE shipments (id INTEGER PRIMARY KEY, order_id INTEGER NOT NULL REFERENCES orders(id), carrier TEXT NOT NULL, service TEXT NOT NULL, tracking_number TEXT UNIQUE, status TEXT NOT NULL CHECK (status IN ('label', 'packed', 'in_transit', 'out_for_delivery', 'delivered', 'returned')), parcels INTEGER NOT NULL DEFAULT 1, weight_g INTEGER NOT NULL, length_cm INTEGER, width_cm INTEGER, height_cm INTEGER, fragile BOOLEAN NOT NULL DEFAULT 0, signature_required BOOLEAN NOT NULL DEFAULT 0, insured BOOLEAN NOT NULL DEFAULT 0, insured_value NUMERIC(10,2), shipping_cost NUMERIC(8,2) NOT NULL, currency TEXT NOT NULL DEFAULT 'EUR', recipient_name TEXT, recipient_phone TEXT, address_line1 TEXT NOT NULL, address_line2 TEXT, city TEXT NOT NULL, postcode TEXT NOT NULL, region TEXT, country TEXT NOT NULL, warehouse TEXT NOT NULL, packed_by TEXT, label_printed_at TEXT NOT NULL, packed_at TEXT, shipped_at TEXT, out_for_delivery_at TEXT, delivered_at TEXT, delivery_attempts INTEGER NOT NULL DEFAULT 0, returned BOOLEAN NOT NULL DEFAULT 0, return_reason TEXT, customer_rating INTEGER CHECK (customer_rating BETWEEN 1 AND 5), notes TEXT, created_at TEXT NOT NULL);
CREATE INDEX orders_customer_idx ON orders(customer_id);
CREATE INDEX orders_paid_idx ON orders(created_at) WHERE status = 'paid';
CREATE INDEX order_items_product_idx ON order_items(product_id);
CREATE INDEX reviews_product_idx ON reviews(product_id);
CREATE TRIGGER products_touch AFTER UPDATE OF price, stock ON products BEGIN UPDATE products SET updated_at = CURRENT_TIMESTAMP WHERE id = NEW.id; END;

INSERT INTO categories (id, name, parent_id) VALUES (1, 'Drinks', NULL), (2, 'Coffee', 1), (3, 'Tea', 1), (4, 'Home', NULL), (5, 'Kitchen', 4), (6, 'Stationery', 4), (7, 'Outdoor', NULL), (8, 'Books', NULL);
INSERT INTO suppliers (id, name, country, email) VALUES (1, 'Nordic Roasters', 'SE', 'orders@nordicroasters.example'), (2, 'Leaf & Co', 'GB', 'trade@leafco.example'), (3, 'Atelier Maison', 'FR', NULL), (4, 'Papierwerk', 'DE', 'hallo@papierwerk.example'), (5, 'Trailhead Supply', 'US', 'wholesale@trailhead.example'), (6, 'Kanso Press', 'JP', 'info@kanso.example');
INSERT INTO products (sku, name, category_id, supplier_id, price, stock, active, attributes) VALUES
  ('COF-001', 'Ethiopia Yirgacheffe 250 g', 2, 1, 14.50, 120, 1, '{"origin":"Ethiopia","roast":"light","weight_g":250}'),
  ('COF-002', 'Colombia Huila 250 g', 2, 1, 12.90, 85, 1, '{"origin":"Colombia","roast":"medium","weight_g":250}'),
  ('COF-003', 'House Espresso 1 kg', 2, 1, 34.00, 40, 1, '{"origin":"Brazil, India","roast":"dark","weight_g":1000}'),
  ('COF-004', 'Decaf Peru 250 g', 2, 1, 13.50, 0, 1, '{"origin":"Peru","roast":"medium","weight_g":250,"decaf":true}'),
  ('COF-005', 'Kenya AA 250 g', 2, 1, 16.00, 12, 1, '{"origin":"Kenya","roast":"light","weight_g":250}'),
  ('TEA-001', 'Earl Grey 100 g', 3, 2, 8.50, 200, 1, '{"type":"black","weight_g":100}'),
  ('TEA-002', 'Sencha 100 g', 3, 2, 11.00, 64, 1, '{"type":"green","weight_g":100}'),
  ('TEA-003', 'Rooibos Vanilla 100 g', 3, 2, 7.90, 150, 1, '{"type":"herbal","weight_g":100,"caffeine":false}'),
  ('TEA-004', 'Darjeeling First Flush 50 g', 3, 2, 15.50, 9, 1, '{"type":"black","weight_g":50}'),
  ('TEA-005', 'Chamomile 50 g', 3, 2, 5.90, 0, 0, '{"type":"herbal","weight_g":50,"caffeine":false}'),
  ('KIT-001', 'Pour-over Dripper', 5, 3, 24.00, 55, 1, '{"material":"ceramic","colour":"white"}'),
  ('KIT-002', 'Gooseneck Kettle', 5, 3, 59.00, 18, 1, '{"material":"steel","volume_ml":900}'),
  ('KIT-003', 'Burr Grinder', 5, 3, 119.00, 7, 1, '{"settings":40,"electric":false}'),
  ('KIT-004', 'Stoneware Mug', 5, 3, 16.00, 240, 1, '{"material":"stoneware","volume_ml":350,"colour":"sand"}'),
  ('KIT-005', 'Glass Teapot', 5, 3, 32.00, 26, 1, '{"material":"glass","volume_ml":800}'),
  ('KIT-006', 'Milk Frother', 5, 3, 28.50, 0, 1, '{"electric":true}'),
  ('KIT-007', 'Paper Filters ×100', 5, 3, 4.50, 500, 1, '{"size":"02"}'),
  ('STA-001', 'Dot Grid Notebook A5', 6, 4, 18.00, 90, 1, '{"pages":192,"paper_gsm":100}'),
  ('STA-002', 'Fountain Pen', 6, 4, 42.00, 22, 1, '{"nib":"F","colour":"black"}'),
  ('STA-003', 'Ink Bottle Blue', 6, 4, 9.50, 75, 1, '{"volume_ml":50}'),
  ('STA-004', 'Weekly Planner 2027', 6, 4, 22.00, 140, 1, '{"year":2027}'),
  ('STA-005', 'Brass Pencil', 6, 4, 26.00, 3, 1, '{"material":"brass"}'),
  ('OUT-001', 'Insulated Bottle 750 ml', 7, 5, 29.00, 110, 1, '{"volume_ml":750,"keeps_hot_h":12}'),
  ('OUT-002', 'Camp Mug Enamel', 7, 5, 14.00, 80, 1, '{"material":"enamel","volume_ml":400}'),
  ('OUT-003', 'Travel Press', 7, 5, 38.00, 15, 1, '{"volume_ml":350}'),
  ('OUT-004', 'Canvas Tote', 7, 5, 19.00, 300, 1, '{"material":"canvas"}'),
  ('OUT-005', 'Picnic Blanket', 7, 5, 49.00, 0, 0, '{"size_cm":[150,200]}'),
  ('BOO-001', 'The World Atlas of Coffee', 8, 6, 35.00, 20, 1, '{"pages":272,"language":"en"}'),
  ('BOO-002', 'The Book of Tea', 8, 6, 12.00, 45, 1, '{"pages":160,"language":"en"}'),
  ('BOO-003', 'Water for Coffee', 8, 6, 28.00, 6, 1, '{"pages":210,"language":"en"}'),
  ('BOO-004', 'Slow Mornings', 8, 6, 24.00, 33, 1, '{"pages":192,"language":"en"}'),
  ('BOO-005', 'Field Notes on Tea', 8, 6, 21.00, 0, 1, NULL),
  ('COF-006', 'Guatemala Antigua 250 g', 2, 1, 13.90, 70, 1, '{"origin":"Guatemala","roast":"medium","weight_g":250}'),
  ('TEA-006', 'Matcha Ceremonial 30 g', 3, 2, 24.00, 28, 1, '{"type":"green","weight_g":30}'),
  ('KIT-008', 'Digital Scale', 5, 3, 36.00, 14, 1, '{"precision_g":0.1}'),
  ('STA-006', 'Letterpress Cards ×10', 6, 4, 16.50, 60, 1, NULL);

WITH RECURSIVE g(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM g WHERE n < $CUSTOMERS)
INSERT INTO customers (email, name, country, created_at)
SELECT lower(f) || '.' || lower(l) || CASE WHEN n > 552 THEN n ELSE '' END || '@example.com', CASE WHEN n % 13 = 0 THEN NULL ELSE f || ' ' || l END, c,
  datetime('2024-03-01', '+' || (n * 1000000 / $CUSTOMERS + n * 7919 % 900) || ' minutes')
FROM (SELECT n, json_extract('["Ada","Ben","Clara","David","Elena","Felix","Grace","Hugo","Ines","Jonas","Kira","Lars","Maya","Nils","Olivia","Pablo","Rosa","Sami","Tara","Umar","Vera","Wim","Yara","Zoe"]', '\$[' || (n % 24) || ']') AS f,
  json_extract('["Andersen","Bauer","Costa","Dubois","Eriksson","Fischer","Garcia","Hansen","Ito","Jansen","Kowalski","Lindqvist","Moreau","Novak","Okafor","Petit","Rossi","Silva","Tanaka","Vogel","Weber","Young","Ziegler"]', '\$[' || (n * 7 % 23) || ']') AS l,
  substr('DEGBFRNLSEPTUSJP', 1 + (n % 8) * 2, 2) AS c FROM g);

-- Orders over the last 15 months, newest first; totals come from their items.
WITH RECURSIVE g(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM g WHERE n < $ORDERS)
INSERT INTO orders (customer_id, status, total, currency, notes, gift, created_at)
SELECT 1 + (n * 7) % $CUSTOMERS, CASE n % 11 WHEN 0 THEN 'cancelled' WHEN 1 THEN 'pending' WHEN 2 THEN NULL ELSE CASE WHEN n % 3 = 0 THEN 'shipped' ELSE 'paid' END END,
  0, CASE WHEN n % 5 = 0 THEN 'GBP' ELSE 'EUR' END,
  CASE WHEN n % 9 = 0 THEN 'Leave at the door' WHEN n % 23 = 0 THEN 'Gift wrap please' WHEN n = 3 THEN printf('%.*c', 5000, 'x') END,
  CASE WHEN n % 13 = 0 THEN NULL WHEN n % 4 = 0 THEN 1 ELSE 0 END,
  datetime('2026-12-01', '-' || (n * 650000 / $ORDERS) || ' minutes') FROM g;
WITH k(k) AS (VALUES (1), (2), (3))
INSERT INTO order_items (order_id, product_id, quantity, unit_price)
SELECT o.id, p.id, 1 + (o.id + k) % 3, p.price FROM orders o JOIN k ON k <= 1 + o.id % 3
JOIN products p ON p.id = 1 + (o.id * 5 + k * 11) % (SELECT count(*) FROM products);
-- A fixed time, not the clock's: the same sizes always make the same file.
UPDATE products SET updated_at = '2026-11-20 09:00:00';
UPDATE orders SET total = (SELECT round(sum(quantity * unit_price), 2) FROM order_items WHERE order_id = orders.id);

WITH RECURSIVE g(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM g WHERE n < $ORDERS / 8)
INSERT INTO reviews (product_id, customer_id, rating, body, created_at)
SELECT 1 + (n * 7) % (SELECT count(*) FROM products), 1 + (n * 13) % $CUSTOMERS, CASE n % 10 WHEN 0 THEN 2 WHEN 1 THEN 3 WHEN 2 THEN 4 WHEN 3 THEN 4 WHEN 4 THEN 1 ELSE 5 END,
  json_extract('["Exactly as described.","Lovely, will buy again.",null,"Arrived a bit late, but worth it.","Smaller than I expected.",null,"Perfect gift.","Great quality for the price."]', '\$[' || (n % 8) || ']'),
  datetime('2026-12-01', '-' || (n * 5200000 / $ORDERS) || ' minutes') FROM g;

-- A shipment for every fourth order that wasn't cancelled; how far it got depends on its age.
INSERT INTO shipments (order_id, carrier, service, tracking_number, status, parcels, weight_g, length_cm, width_cm, height_cm, fragile, signature_required, insured, insured_value, shipping_cost, currency, recipient_name, recipient_phone, address_line1, address_line2, city, postcode, region, country, warehouse, packed_by, label_printed_at, packed_at, shipped_at, out_for_delivery_at, delivered_at, delivery_attempts, returned, return_reason, customer_rating, notes, created_at)
SELECT o.id, carrier, CASE WHEN o.id % 5 = 0 THEN 'express' WHEN o.id % 7 = 0 THEN 'economy' ELSE 'standard' END,
  upper(substr(carrier, 1, 3)) || printf('%010d', o.id * 7919 % 9999999999), st,
  1 + (o.id % 9 = 0), 250 + o.id * 37 % 4800, 15 + o.id % 40, 10 + o.id % 25, CASE WHEN o.id % 6 = 0 THEN NULL ELSE 4 + o.id % 30 END,
  o.id % 8 = 0, o.total > 150, o.total > 100, CASE WHEN o.total > 100 THEN o.total END,
  round(3.90 + (o.id % 5) * 1.5 + (o.id % 5 = 0) * 6, 2), o.currency,
  c.name, CASE WHEN o.id % 4 = 0 THEN NULL ELSE '+' || (30 + o.id % 60) || ' ' || printf('%09d', o.id * 104729 % 999999999) END,
  (1 + o.id % 180) || ' ' || json_extract('["Harbour Street","Mill Lane","Station Road","Linden Allee","Rue des Fleurs","Kanalgatan","Park Avenue","Oak Row"]', '\$[' || (o.id % 8) || ']'),
  CASE WHEN o.id % 5 = 0 THEN 'Flat ' || (1 + o.id % 40) END,
  json_extract('{"DE":"Berlin","GB":"Leeds","FR":"Lyon","NL":"Utrecht","SE":"Malmö","PT":"Porto","US":"Denver","JP":"Osaka"}', '\$.' || c.country),
  printf('%05d', o.id * 31 % 99999), CASE c.country WHEN 'US' THEN 'CO' WHEN 'GB' THEN 'West Yorkshire' END, coalesce(c.country, 'DE'),
  CASE WHEN o.id % 3 = 0 THEN 'Rotterdam' ELSE 'Leipzig' END,
  CASE WHEN st = 'label' THEN NULL ELSE json_extract('["amira","bo","chen","dario","emma"]', '\$[' || (o.id % 5) || ']') END,
  datetime(o.created_at, '+3 hours'),
  CASE WHEN st <> 'label' THEN datetime(o.created_at, '+20 hours') END,
  CASE WHEN st NOT IN ('label', 'packed') THEN datetime(o.created_at, '+1 day', '+9 hours') END,
  CASE WHEN st IN ('out_for_delivery', 'delivered', 'returned') THEN datetime(o.created_at, '+3 days', '+7 hours') END,
  CASE WHEN st IN ('delivered', 'returned') THEN datetime(o.created_at, '+3 days', '+' || (9 + o.id % 8) || ' hours') END,
  CASE WHEN st IN ('delivered', 'returned') THEN 1 + (o.id % 17 = 0) ELSE 0 END,
  st = 'returned', CASE WHEN st = 'returned' THEN json_extract('["Damaged in transit","Wrong size","Changed my mind"]', '\$[' || (o.id % 3) || ']') END,
  CASE WHEN st = 'delivered' AND o.id % 3 = 0 THEN 3 + o.id % 3 END,
  CASE WHEN o.id % 29 = 0 THEN 'Leave with neighbour' WHEN o.id % 31 = 0 THEN 'Ring twice' END,
  datetime(o.created_at, '+2 hours')
FROM (SELECT o.*, CASE WHEN o.created_at > '2026-11-29' THEN CASE o.id / 4 % 2 WHEN 0 THEN 'label' ELSE 'packed' END
    WHEN o.created_at > '2026-11-25' THEN CASE o.id / 4 % 2 WHEN 0 THEN 'in_transit' ELSE 'out_for_delivery' END
    WHEN o.id % 41 = 0 THEN 'returned' ELSE 'delivered' END AS st,
    json_extract('["DHL","PostNord","UPS","DPD","Royal Mail"]', '\$[' || (o.id % 5) || ']') AS carrier
  FROM orders o WHERE o.id % 4 = 0 AND o.status IS NOT 'cancelled') o
JOIN customers c ON c.id = o.customer_id;
CREATE INDEX shipments_order_idx ON shipments(order_id);

CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 150;
CREATE VIEW product_sales AS
SELECT p.id, p.sku, p.name, coalesce(sum(i.quantity), 0) AS units, coalesce(round(sum(i.quantity * i.unit_price), 2), 0) AS revenue
FROM products p LEFT JOIN order_items i ON i.product_id = p.id GROUP BY p.id;
SQL
cat > "$D/config.toml" <<TOML
[[labels]]
id = "11111111-1111-4111-8111-111111111111"
name = "Local"
colour = "green"

[[connections]]
id = "33333333-3333-4333-8333-333333333333"
name = "Shop"
label = "11111111-1111-4111-8111-111111111111"

[connections.target]
driver = "sqlite"
path = "$D/shop.sqlite"
TOML
# The demo's saved queries (the browser build has the same ones), unless it has its own.
[ -f "$D/saved-queries.toml" ] || cp "$(dirname "$0")/../crates/app/web/saved-queries.toml" "$D/"
echo "Demo written to $D (config: $D/config.toml)"
