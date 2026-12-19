# The bundled upgrade path needs both MongoDB 2.6 and 7, plus standalone tools.
MONGO_BINS := $(addprefix tmp/mongo/,mongo mongod mongodump mongod7 mongorestore7 mongosh)

# Verify even when the archive came from the CI cache.
define extract_mongo
	echo "$(1)  $<" | sha256sum -c -
	mkdir -p $(@D)
	tar -xOf "$<" "$(patsubst %.tar.xz,%,$(patsubst %.tgz,%,$(<F)))/bin/$(2)" > "$@.part"
	chmod 755 "$@.part"
	mv "$@.part" "$@"
endef

hack/sandstorm-171.tar.xz:
	$(call download,https://dl.sandstorm.org/sandstorm-171.tar.xz)
tmp/mongo/mongo tmp/mongo/mongod: hack/sandstorm-171.tar.xz deps/mongo.mk
	$(call extract_mongo,ebffd643dffeba349f139bee34e4ce33fd9b1298fafc1d6a31eb35a191059a99,$(@F))

hack/mongodb-linux-x86_64-2.6.12.tgz:
	$(call download,https://fastdl.mongodb.org/linux/mongodb-linux-x86_64-2.6.12.tgz)
tmp/mongo/mongodump: hack/mongodb-linux-x86_64-2.6.12.tgz deps/mongo.mk
	$(call extract_mongo,6d6415ac068825d1aed23f9482080ce3551bfac828d9570be1d72990d5f441b0,mongodump)

hack/mongodb-linux-x86_64-ubuntu2004-7.0.45.tgz:
	$(call download,https://fastdl.mongodb.org/linux/mongodb-linux-x86_64-ubuntu2004-7.0.45.tgz)
tmp/mongo/mongod7: hack/mongodb-linux-x86_64-ubuntu2004-7.0.45.tgz deps/mongo.mk
	$(call extract_mongo,9a9c20d284f91f12ba142b730085a97db7e86ad8d9676d71f88a0f0f005cfd2e,mongod)

hack/mongodb-database-tools-ubuntu2004-x86_64-100.10.0.tgz:
	$(call download,https://fastdl.mongodb.org/tools/db/mongodb-database-tools-ubuntu2004-x86_64-100.10.0.tgz)
tmp/mongo/mongorestore7: hack/mongodb-database-tools-ubuntu2004-x86_64-100.10.0.tgz deps/mongo.mk
	$(call extract_mongo,74583f31eb2fefa4b7016b525b0f50209a4e20364f41719cc8c93b7156e49937,mongorestore)

hack/mongosh-2.3.8-linux-x64.tgz:
	$(call download,https://downloads.mongodb.com/compass/mongosh-2.3.8-linux-x64.tgz)
tmp/mongo/mongosh: hack/mongosh-2.3.8-linux-x64.tgz deps/mongo.mk
	$(call extract_mongo,23edb768189663aaa9732a2340a25b5fc05a314940538809a7840be7f2ce221f,mongosh)
