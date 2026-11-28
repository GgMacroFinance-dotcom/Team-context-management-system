#!/usr/bin/env bash
# 在 Docker 里起一个官方 AFFiNE（钉死版本），给 S0 的端到端测试用。照 AFFiNE 的 `.docker/selfhost/compose.yml` 的意思起三个容器。
# 管理员账号的邮箱和密码从环境变量来（AFFINE_TEST_EMAIL、AFFINE_TEST_PASSWORD），不写进仓库。
#
#   AFFINE_TEST_EMAIL=admin@tcms.test AFFINE_TEST_PASSWORD=... scripts/affine-web/start-affine.sh
#
# 已经起过的容器会照旧再启动，不重建；要从头来先 `docker rm -f affine_server affine_pg affine_redis`。
set -euo pipefail
VERSION="${AFFINE_VERSION:-0.27.5-beta.3}"
IMAGE="ghcr.io/toeverything/affine:$VERSION"
: "${AFFINE_TEST_EMAIL:?要设 AFFINE_TEST_EMAIL}" "${AFFINE_TEST_PASSWORD:?要设 AFFINE_TEST_PASSWORD}"
ENV=(-e REDIS_SERVER_HOST=affine_redis -e DATABASE_URL=postgresql://affine@affine_pg:5432/affine
     -e DEPLOYMENT_TYPE=selfhosted -e AFFINE_INDEXER_ENABLED=false)

docker network inspect affine >/dev/null 2>&1 || docker network create affine >/dev/null
if docker inspect affine_server >/dev/null 2>&1; then
  docker start affine_pg affine_redis >/dev/null; sleep 3; docker start affine_server >/dev/null
else
  docker run -d --name affine_pg --network affine -e POSTGRES_USER=affine -e POSTGRES_DB=affine \
    -e POSTGRES_HOST_AUTH_METHOD=trust pgvector/pgvector:pg16 >/dev/null
  docker run -d --name affine_redis --network affine redis:7 >/dev/null
  sleep 8
  docker run --rm --network affine "${ENV[@]}" "$IMAGE" sh -c 'node ./scripts/self-host-predeploy.js'
  docker run -d --name affine_server --network affine -p 3010:3010 "${ENV[@]}" "$IMAGE" >/dev/null
fi
for _ in $(seq 60); do curl -sf --noproxy '*' http://127.0.0.1:3010/info >/dev/null && break; sleep 2; done
curl -sf --noproxy '*' http://127.0.0.1:3010/info; echo
# 第一个账号（管理员）。已经建过时服务端会拒，不算错。
curl -s --noproxy '*' -X POST http://127.0.0.1:3010/api/setup/create-admin-user -H 'content-type: application/json' \
  -d "$(node -e 'console.log(JSON.stringify({email:process.env.AFFINE_TEST_EMAIL,password:process.env.AFFINE_TEST_PASSWORD}))')" >/dev/null || true
