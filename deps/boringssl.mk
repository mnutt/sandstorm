# CI keys the two static libraries on this recipe, the compiler and the submodule pin.
deps/boringssl/build/Makefile: | tmp/.deps $(LLVM_BUILD)
	@$(call color,configuring BoringSSL)
	@mkdir -p deps/boringssl/build
	cd deps/boringssl/build && cmake -DBUILD_TESTING=OFF -DCMAKE_BUILD_TYPE=Release \
		-DCMAKE_C_COMPILER="$(CC)" -DCMAKE_CXX_COMPILER="$(CXX)" \
		-DCMAKE_C_FLAGS="-fPIE" -DCMAKE_CXX_FLAGS="-fPIE" ..

# Let BoringSSL check its source dependencies after a submodule update.
deps/boringssl/build/libssl.a: deps/boringssl/build/Makefile FORCE
	@$(call color,building BoringSSL)
	$(MAKE) -C deps/boringssl/build ssl -j$(PARALLEL)

# The ssl target also builds libcrypto.a, which can change independently of libssl.a.
deps/boringssl/build/libcrypto.a: | deps/boringssl/build/libssl.a
