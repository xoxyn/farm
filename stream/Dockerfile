FROM node:22-alpine AS deps
WORKDIR /app
RUN npm install -g pnpm@12.26.0
COPY package.json pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile --ignore-scripts

FROM node:22-alpine
WORKDIR /app
ENV NODE_ENV=production
COPY --from=deps /app/node_modules ./node_modules
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY src ./src
USER node
EXPOSE 3000
CMD ["node_modules/.bin/tsx", "src/server.ts"]
