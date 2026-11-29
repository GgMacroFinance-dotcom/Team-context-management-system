-- 多人同时改一条（docs/editor.md E5）：房间里还没写进提交的改动。停手几秒就会写成提交，所以平时这张表是空的；
-- 服务重启、写提交出错、房间外面先改了时，没写进去的留在这里，下次有人进这一条的房间时接着改。
--
-- state 是整份 Yjs 文档（update v1 编码），服务端不懂里面的块；snapshot 是最后写进去的标题、正文、标签、复核日期。
-- epoch 是这份文档的“代”：重新播种以后换一个，浏览器断线重连时靠它判断手里那份能不能接着同步。
-- 只给服务自己用（审核页的房间），agent 读不到，不用行级安全。
CREATE TABLE collab_rooms (
    item_id text PRIMARY KEY,
    epoch bigint NOT NULL,
    revision integer NOT NULL,
    snapshot jsonb NOT NULL,
    state bytea NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now()
);
