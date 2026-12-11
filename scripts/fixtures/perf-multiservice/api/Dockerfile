FROM oven/bun:1.4.4-slim
WORKDIR /srv
COPY . /srv
RUN bun build /srv/src/server.ts --target=bun --outfile=/srv/dist/server.js
CMD ["bun", "/srv/dist/server.js"]
