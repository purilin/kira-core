CREATE TABLE memory_labels (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK(enabled IN (0,1))
);

CREATE TABLE memory_label_aliases (
    alias TEXT PRIMARY KEY,
    label_id TEXT NOT NULL REFERENCES memory_labels(id)
);
CREATE INDEX memory_label_alias_owner ON memory_label_aliases(label_id);
CREATE INDEX memory_interests_by_label ON memory_interests(label);

INSERT INTO memory_labels VALUES
 ('astronomy','astronomy','Astronomy and stargazing',1),
 ('outdoors','outdoors','Outdoor activities',1),
 ('music','music','Music and instruments',1),
 ('cooking','cooking','Cooking and recipes',1),
 ('reading','reading','Books and reading',1),
 ('games','games','Games and gaming',1);
INSERT INTO memory_label_aliases VALUES
 ('观星','astronomy'),('流星','astronomy'),('星空','astronomy'),('天很清','astronomy'),('astronomy','astronomy'),('stargazing','astronomy'),
 ('徒步','outdoors'),('露营','outdoors'),('散步','outdoors'),('outdoors','outdoors'),('hiking','outdoors'),
 ('音乐','music'),('歌曲','music'),('乐器','music'),('music','music'),('song','music'),
 ('做饭','cooking'),('食谱','cooking'),('烹饪','cooking'),('cooking','cooking'),('recipe','cooking'),
 ('读书','reading'),('小说','reading'),('书单','reading'),('books','reading'),('reading','reading'),
 ('游戏','games'),('联机','games'),('游戏机','games'),('gaming','games'),('game','games'),('games','games');
