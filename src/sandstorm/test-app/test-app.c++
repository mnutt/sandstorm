// Copyright (c) 2014 Sandstorm Development Group, Inc.
// Licensed under the MIT License:
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.

#include <cstring>
#include <kj/encoding.h>
#include <iostream>
#include <map>

#include <sys/time.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <unistd.h>

#include <kj/main.h>
#include <kj/debug.h>
#include <kj/io.h>
#include <kj/async-io.h>
#include <capnp/rpc-twoparty.h>
#include <capnp/serialize.h>
#include <capnp/serialize-packed.h>

#include <sandstorm/util.h>
#include <sandstorm/grain.capnp.h>
#include <sandstorm/email.capnp.h>
#include <sandstorm/ip.capnp.h>
#include <sandstorm/web-session.capnp.h>
#include <sandstorm/api-session.capnp.h>
#include <sandstorm/hack-session.capnp.h>
#include <sandstorm/test-app/test-app.capnp.h>

namespace sandstorm {
namespace testapp {
namespace {

typedef unsigned int uint;
typedef unsigned char byte;

// Collect the loopback fixture's response until its TCP half-close.
class EchoSink final: public ByteStream::Server {
public:
  explicit EchoSink(kj::Own<kj::PromiseFulfiller<kj::String>> result): result(kj::mv(result)) {}
  kj::Promise<void> write(WriteContext ctx) override {
    data.addAll(ctx.getParams().getData().asChars());
    return kj::READY_NOW;
  }
  kj::Promise<void> done(DoneContext) override {
    result->fulfill(kj::str(data.asPtr()));
    return kj::READY_NOW;
  }
private:
  kj::Vector<char> data;
  kj::Own<kj::PromiseFulfiller<kj::String>> result;
};

class DatagramEchoSink final: public UdpPort::Server {
public:
  explicit DatagramEchoSink(kj::Own<kj::PromiseFulfiller<kj::String>> reply): reply(kj::mv(reply)) {}
  kj::Promise<void> send(SendContext context) override {
    reply->fulfill(kj::str(context.getParams().getMessage().asChars()));
    return kj::READY_NOW;
  }
private:
  kj::Own<kj::PromiseFulfiller<kj::String>> reply;
};

// Both endpoints should share our source port. On the second reply, ask
// the peer to direct its next response to a different capability.
class DatagramRelay final: public UdpPort::Server {
public:
  explicit DatagramRelay(UdpPort::Client next): next(kj::mv(next)) {}
  kj::Promise<void> send(SendContext ctx) override {
    if (++received == 2) {
      auto req = ctx.getParams().getReturnPort().sendRequest();
      req.setMessage("redirected"_kj.asBytes());
      req.setReturnPort(next);
      return req.send().ignoreResult();
    }
    return kj::READY_NOW;
  }
private:
  UdpPort::Client next;
  uint received = 0;
};

class ListenerStream final: public ByteStream::Server {
public:
  explicit ListenerStream(ByteStream::Client peer): peer(kj::mv(peer)) {}
  kj::Promise<void> write(WriteContext ctx) override {
    auto bytes = ctx.getParams().getData().asChars();
    auto expected = "listener probe"_kj.asArray();
    KJ_REQUIRE(offset + bytes.size() <= expected.size() &&
        expected.slice(offset, offset + bytes.size()) == bytes);
    offset += bytes.size();
    return kj::READY_NOW;
  }
  kj::Promise<void> done(DoneContext) override {
    KJ_REQUIRE(offset == "listener probe"_kj.size());
    auto write = peer.writeRequest();
    write.setData("ok"_kj.asBytes());
    return write.send().then([this]() { return peer.doneRequest().send().ignoreResult(); });
  }
private:
  ByteStream::Client peer;
  size_t offset = 0;
};
class ListenerTcp final: public TcpPort::Server {
  kj::Promise<void> connect(ConnectContext ctx) override {
    ctx.getResults().setUpstream(kj::heap<ListenerStream>(ctx.getParams().getDownstream()));
    return kj::READY_NOW;
  }
};
class ListenerUdp final: public UdpPort::Server {
  kj::Promise<void> send(SendContext ctx) override {
    auto p = ctx.getParams();
    if (p.getMessage() == "hold"_kj.asBytes()) return kj::NEVER_DONE;
    if (p.getMessage() == "listener probe"_kj.asBytes()) {
      auto req = p.getReturnPort().sendRequest();
      req.setMessage("ok"_kj.asBytes());
      return req.send().ignoreResult();
    }
    return kj::READY_NOW;
  }
};

static uint scheduledCallbackSaves = 0;

class ScheduledJobCallbackImpl final: public PersistentCallback::Server {
public:

  ScheduledJobCallbackImpl(kj::String refStr, bool shouldCancel,
                           sandstorm::SandstormApi<>::Client api)
    : refStr(kj::mv(refStr)), shouldCancel(shouldCancel), api(kj::mv(api)) {}

  kj::Promise<void> save(SaveContext context) override {
    auto results = context.getResults();
    ++scheduledCallbackSaves;
    auto sb = results.initObjectId().initScheduledCallback();
    sb.setShouldCancel(shouldCancel);
    sb.setRefStr(refStr);
    results.initLabel().setDefaultText("some label");
    return kj::READY_NOW;
  }

  kj::Promise<void> run(RunContext context) override {
    std::cout << "Running job " << refStr.cStr() << std::endl;
    context.getResults().setCancelFutureRuns(shouldCancel);
    if (refStr == "cold-activity") {
      auto request = api.backgroundActivityRequest();
      auto event = request.initEvent();
      event.setType(0);
      event.setPath("scheduled/activity");
      return request.send().ignoreResult();
    }
    return kj::READY_NOW;
  }
private:
  kj::String refStr;
  bool shouldCancel;
  sandstorm::SandstormApi<>::Client api;
};

// =======================================================================================

static uint activityProofSaves = 0;

class TestPowerboxCapImpl final: public TestPowerboxCap::Server {
public:
  explicit TestPowerboxCapImpl(kj::String text): text(kj::mv(text)) {}

  kj::Promise<void> save(SaveContext context) override {
    auto results = context.getResults();
    if (text == "activity-proof-probe") ++activityProofSaves;
    results.initObjectId().setText(text);
    results.initLabel().setDefaultText("some label");
    return kj::READY_NOW;
  }

  kj::Promise<void> derive(DeriveContext context) override {
    context.getResults().setCap(kj::heap<TestPowerboxCapImpl>(kj::str(text, " child")));
    return kj::READY_NOW;
  }

  kj::Promise<void> read(ReadContext context) override {
    context.getResults().setText(text);
    return kj::READY_NOW;
  }

private:
  kj::String text;
};

// =======================================================================================

void testSystemApi() {
  // Test that some syscalls & platform APIs work as expected. Print a success
  // message to the console so the test suite can verify this.

  std::cout << "Testing System APIs" << std::endl;

  auto result = kj::runCatchingExceptions([]() {
    // Test use of /dev/shm:
    const char *obj_name = "/some-shm-obj";
    int shm_fd;
    KJ_SYSCALL(shm_fd = shm_open(obj_name, O_RDWR|O_CREAT, 0700));
    KJ_DEFER(KJ_SYSCALL(shm_unlink(obj_name)));

    // Make sure the mapping actually works:
    int *mapped = (int *)mmap(
      nullptr, sizeof(int), PROT_READ|PROT_WRITE, MAP_SHARED, shm_fd, 0
    );
    KJ_ASSERT(mapped != MAP_FAILED, "mmap() failed");
    KJ_ASSERT(close(shm_fd) == 0, "Closing shm_fd failed");
    KJ_SYSCALL(munmap(mapped, sizeof(int)));
  });

  KJ_IF_MAYBE(exception, result) {
    auto msg = kj::str(*exception);
    std::cout << msg.cStr() << std::endl;
    throw(*exception);
  }

  std::cout << "testSystemApi() passed." << std::endl;
}

// =======================================================================================

static uint wakeCancellations = 0;
class TestOngoingNotification final: public sandstorm::OngoingNotification::Server {
public:
  explicit TestOngoingNotification(kj::Promise<void> reply): reply(kj::mv(reply).fork()) {}

  kj::Promise<void> cancel(CancelContext context) override {
    ++wakeCancellations;
    return reply.addBranch();
  }
private:
  kj::ForkedPromise<void> reply;
};

class WebSessionImpl final: public sandstorm::WebSession::Server {
public:
  WebSessionImpl(sandstorm::UserInfo::Reader userInfo,
                 sandstorm::SessionContext::Client context,
                 sandstorm::SandstormApi<>::Client& api,
                 capnp::TwoPartyVatNetwork::Connection& conn,
                 kj::Timer& timer, Handle::Client& claimedHandle, SessionContext::Client& retainedContext,
                 bool isPowerboxRequest = false,
                 kj::String apiDetails = nullptr)
      : isPowerboxRequest(isPowerboxRequest), apiDetails(kj::mv(apiDetails)),
        canEdit(userInfo.getPermissions().size() > 0 && userInfo.getPermissions()[0]),
        visitor(kj::str(userInfo.getDisplayName().getDefaultText(),
            userInfo.hasIdentityId() ? "/id" : "", userInfo.hasIdentity() ? "/cap" : "")),
        identity(userInfo.getIdentity()),
        sessionContext(kj::mv(context)),
        api(api),
        conn(conn), timer(timer), claimedHandle(claimedHandle), retainedContext(retainedContext) {}

  kj::Promise<void> get(GetContext context) override {
    // HTTP GET request.

    auto path = context.getParams().getPath();

    if (path == "") {
      auto response = context.getResults().initContent();
      response.setMimeType("text/html");
      response.initBody().setBytes(isPowerboxRequest ? *TEST_POWERBOX_HTML : *TEST_APP_HTML);
      return kj::READY_NOW;
    } else if (path == "api-details") {
      auto content = context.getResults().initContent();
      content.setMimeType("text/plain");
      content.getBody().setBytes(apiDetails.asBytes());
      return kj::READY_NOW;
    } else if (path == "visitor") {
      auto content = context.getResults().initContent();
      content.setMimeType("text/plain");
      content.getBody().setBytes(visitor.asBytes());
      return kj::READY_NOW;
    } else if (path == "editing-permission") {
      auto content = context.getResults().initContent();
      content.setMimeType("text/plain");
      content.getBody().setBytes(kj::StringPtr(canEdit ? "editor" : "viewer").asBytes());
      return kj::READY_NOW;
    } else if (path == "shutdown" || path == "/shutdown/") {
      auto staticFd = raiiOpen("/var/www/index.html", O_RDWR|O_CREAT|O_TRUNC);
      auto data = TEST_SHUTDOWN_HTML.get();
      KJ_SYSCALL(write(staticFd.get(), data.begin(), data.size()));
      auto response = context.getResults();
      auto content = response.initContent();
      content.setStatusCode(sandstorm::WebSession::Response::SuccessCode::OK);
      content.setMimeType("text/plain");

      // After sending the return message, shut down the connection and then
      // exit.
      //
      // We need to wait for the return message to actually be sent,
      // otherwise the supervisor will try to re-connect in order to retry
      // the method call, which will start us back up again.
      kj::evalLast([this]() {
        return conn.shutdown().then([]() {
          exit(0);
        });
      }).detach([](kj::Exception&& e) {
        KJ_FAIL_ASSERT(e);
      });

      return kj::READY_NOW;
    } else if (path == "owner-address") {
      return sessionContext.castAs<sandstorm::HackSessionContext>().getUserAddressRequest().send()
          .then([context](auto result) mutable {
        auto text = kj::str(result.getName(), "\n", result.getAddress());
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        content.getBody().setBytes(text.asBytes());
      });
    } else if (path == "identity-profile") {
      return identity.getProfileRequest().send().then([context](auto result) mutable {
        auto profile = result.getProfile();
        auto name = kj::str(profile.getDisplayName().getDefaultText());
        return profile.getPicture().getUrlRequest().send().then(
            [context, name = kj::mv(name)](auto asset) mutable {
          auto text = kj::str(name, "\n", asset.getProtocol() == sandstorm::StaticAsset::Protocol::HTTPS
              ? "https://" : "http://", asset.getHostPath());
          auto content = context.getResults().initContent();
          content.setMimeType("text/plain");
          content.getBody().setBytes(text.asBytes());
        });
      });
    } else if (path == "identity-id") {
      auto request = api.getIdentityIdRequest();
      request.setIdentity(identity);
      return request.send().then([context](auto result) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("application/octet-stream");
        content.getBody().setBytes(result.getId());
      }, [context](kj::Exception&& error) mutable {
        auto content = context.getResults().initServerError();
        KJ_LOG(ERROR, error);
        content.setDescriptionHtml("Could not resolve test identity");
      });
    } else if (path == "publicId" || path == "publicId/") {
      return sessionContext.castAs<sandstorm::HackSessionContext>()
        .getPublicIdRequest()
        .send()
        .then([context](auto args) mutable {
          auto response = context.getResults();
          auto content = response.initContent();
          content.setStatusCode(sandstorm::WebSession::Response::SuccessCode::OK);
          content.setMimeType("text/plain");
          content.getBody().setBytes(args.getAutoUrl().asBytes());
        });
    } else {
      auto error = context.getResults().initClientError();
      error.setStatusCode(sandstorm::WebSession::Response::ClientErrorCode::NOT_FOUND);
      return kj::READY_NOW;
    }
  }

  kj::Promise<void> post(PostContext context) override {
    // HTTP POST request.

    auto params = context.getParams();
    auto path = params.getPath();

    if (path == "retain-session-context") {
      retainedContext = sessionContext;
      context.getResults().initNoContent();
      return kj::READY_NOW;
    } else if (path == "check-retained-context") {
      return retainedContext.castAs<HackSessionContext>().getUserAddressRequest().send().then(
          [context](auto) mutable {
        context.getResults().initContent().initBody().setBytes(kj::StringPtr("live").asBytes());
      }, [context](kj::Exception&& e) mutable {
        KJ_REQUIRE(e.getType() == kj::Exception::Type::DISCONNECTED);
        context.getResults().initContent().initBody().setBytes(kj::StringPtr("revoked").asBytes());
      });
    } else if (path == "fulfill") {
      // Fulfill powerbox request by creating a new capability with the input text.
      context.getResults().initNoContent();

      auto req = sessionContext.fulfillRequestRequest();
      req.setCap(kj::heap<TestPowerboxCapImpl>(
          kj::str(context.getParams().getContent().getContent().asChars())));
      req.setDescriptor(TEST_DESC);

      return req.send().ignoreResult();
    } else if (path == "session-mail-recipient-limit" || path == "session-mail") {
      auto req = sessionContext.castAs<sandstorm::EmailSendPort>().sendRequest();
      auto email = req.initEmail();
      auto recipients = email.initTo(path == "session-mail" ? 1 : 21);
      for (auto recipient: recipients) recipient.setAddress("recipient@example.test");
      if (path == "session-mail") email.initCc(1)[0].setAddress("unavailable@example.test");
      email.setSubject("Session mail");
      email.setText("Sent by the test grain");
      auto attachment = email.initAttachments(1)[0];
      attachment.setContentType("application/octet-stream");
      attachment.setContent(context.getParams().getContent().getContent());
      return req.send().then([context](auto) mutable {
        context.getResults().initNoContent();
      }, [context](kj::Exception&& error) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        content.getBody().setBytes(error.getDescription().asBytes());
      });
    } else if (path == "session-event" || path == "unthreaded-event" || path == "empty-thread-event") {
      auto req = sessionContext.activityRequest();
      auto event = req.initEvent();
      event.setType(path == "empty-thread-event" ? 3 : 0);
      event.setPath("messages/1");
      if (path != "unthreaded-event") {
        event.initThread().setPath(path == "empty-thread-event" ? "" : "messages");
      }
      event.initNotification().initCaption().setDefaultText("Session message");
      return req.send().then([context](auto) mutable { context.getResults().initNoContent(); });
    } else if (path == "background-event" || path == "background-mention" ||
               path == "unknown-event" || path == "obsolete-event") {
      auto req = api.backgroundActivityRequest();
      auto event = req.initEvent();
      event.setType(path == "unknown-event" ? 99 : path == "obsolete-event" ? 2 : path == "background-mention" ? 1 : 0);
      event.setPath("messages/1");
      event.initThread().setPath("messages");
      event.initNotification().initCaption().setDefaultText("Message body");
      if (path == "background-mention") {
        auto user = event.initUsers(1)[0];
        user.setIdentity(identity);
        user.setMentioned(true);
      }
      if (path == "unknown-event" || path == "obsolete-event") {
        TestPowerboxCap::Client probe(kj::heap<TestPowerboxCapImpl>(kj::str("activity-proof-probe")));
        event.initUsers(1)[0].setIdentity(probe.castAs<sandstorm::Identity>());
      }
      return req.send().then([context](auto) mutable { context.getResults().initNoContent(); });
    } else if (path == "activity-proof-saves") {
      auto count = kj::str(activityProofSaves);
      context.getResults().initContent().getBody().setBytes(count.asBytes());
      return kj::READY_NOW;
    } else if (path == "hold-wake-lock") {
      auto req = api.stayAwakeRequest();
      req.initDisplayInfo().initCaption().setDefaultText("Test wake lock");
      kj::Promise<void> reply = kj::READY_NOW;
      if (params.getContent().getContent().asChars() == "defer-cancel-reply"_kj) {
        auto pending = kj::newPromiseAndFulfiller<void>();
        wakeCancelReply = kj::mv(pending.fulfiller);
        reply = kj::mv(pending.promise);
      }
      req.setNotification(kj::heap<TestOngoingNotification>(kj::mv(reply)));
      return req.send().then([this, context](auto result) mutable {
        wakeLock = result.getHandle();
        context.getResults().initContent().getBody().initBytes(0);
      });
    } else if (path == "restore-wake-callback") {
      auto req = api.restoreRequest();
      req.setToken(params.getContent().getContent());
      return req.send().then([this, context](auto response) mutable {
        wakeCallback = response.getCap().template castAs<sandstorm::OngoingNotification>();
        context.getResults().initNoContent();
      });
    } else if (path == "offer-wake-callback") {
      auto req = sessionContext.offerRequest();
      req.setCap(wakeCallback);
      req.setDescriptor(TEST_DESC);
      return req.send().then([context](auto) mutable { context.getResults().initNoContent(); });
    } else if (path == "cancel-wake-callback") {
      return wakeCallback.cancelRequest().send().then([context](auto) mutable {
        context.getResults().initNoContent();
      });
    } else if (path == "finish-wake-cancel") {
      KJ_REQUIRE(wakeCancelReply.get() != nullptr);
      wakeCancelReply->fulfill();
      wakeCancelReply = nullptr;
      context.getResults().initNoContent();
      return kj::READY_NOW;
    } else if (path == "wake-cancellations") {
      auto count = kj::str(wakeCancellations);
      context.getResults().initContent().getBody().setBytes(count.asBytes());
      return kj::READY_NOW;
    } else if (path == "schedule-wake-release") {
      timer.afterDelay(2 * kj::SECONDS).attach(kj::mv(wakeLock)).detach([](kj::Exception&& e) {
        KJ_FAIL_ASSERT(e);
      });
      context.getResults().initContent().getBody().initBytes(0);
      return kj::READY_NOW;
    } else if (path == "release-wake-lock") {
      wakeLock = nullptr;
      context.getResults().initContent().getBody().initBytes(0);
      return kj::READY_NOW;
    } else if (path == "save-held-handle" || path == "save-wake-callback" || path == "save-session-identity" || path == "save-claimed-identity" || path == "save-app-object" || path == "save-claimed-object" || path == "save-email-proof" || path == "save-verifier" || path == "save-view" || path == "save-http" || path == "save-network" || path == "save-interface") {
      auto req = api.saveRequest();
      if (path == "save-held-handle") {
        req.setCap(claimedHandle);
      } else if (path == "save-wake-callback") {
        req.setCap(wakeCallback);
      } else if (path == "save-interface") {
        req.setCap(claimedInterface);
      } else if (path == "save-network") {
        req.setCap(claimedNetwork);
      } else if (path == "save-http") {
        req.setCap(claimedHttp);
      } else if (path == "save-view") {
        req.setCap(claimedView);
      } else if (path == "save-verifier") {
        req.setCap(verifier);
      } else if (path == "save-email-proof") {
        req.setCap(emailProof);
      } else if (path == "save-app-object") {
        req.setCap(kj::heap<TestPowerboxCapImpl>(
            kj::str(context.getParams().getContent().getContent().asChars())));
      } else if (path == "save-claimed-object") {
        req.setCap(claimedObject);
      } else {
        req.setCap(path == "save-session-identity" ? identity : claimedIdentity);
      }
      req.initLabel().setDefaultText("Session visitor");
      return req.send().then([context](auto result) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        content.getBody().setBytes(result.getToken());
      });
    } else if (path == "release-held-handle") {
      claimedHandle = nullptr;
      context.getResults().initNoContent();
      return kj::READY_NOW;
    } else if (path == "claim-handle") {
      auto claim = sessionContext.claimRequestRequest();
      claim.setRequestToken(kj::str(params.getContent().getContent().asChars()));
      return claim.send().then([this, context](auto result) mutable {
        claimedHandle = result.getCap().template castAs<Handle>();
        context.getResults().initNoContent();
      });
    } else if (path == "resave-grant") {
      auto restore = api.restoreRequest();
      restore.setToken(params.getContent().getContent());
      auto save = api.saveRequest();
      save.setCap(restore.send().getCap());
      save.initLabel().setDefaultText("Restored capability");
      return save.send().then([context](auto result) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        content.getBody().setBytes(result.getToken());
      });
    } else if (path == "derive-claimed-object" || path == "restore-claimed-object" ||
               path == "held-object") {
      if (path == "derive-claimed-object") {
        claimedObject = claimedObject.deriveRequest().send().getCap();
      }
      if (path == "restore-claimed-object") {
        auto req = api.restoreRequest();
        req.setToken(params.getContent().getContent());
        claimedObject = req.send().getCap().castAs<TestPowerboxCap>();
      }
      return claimedObject.readRequest().send().then(
          [context](auto response) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        content.getBody().setBytes(response.getText().asBytes());
      });
    } else if (path == "session-identity-id" || path == "held-identity-id") {
      auto req = api.getIdentityIdRequest();
      req.setIdentity(path == "session-identity-id" ? identity : claimedIdentity);
      return req.send().then([context](auto result) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        content.getBody().setBytes(kj::encodeHex(result.getId()).asBytes());
      });
    } else if (path == "restore-session-identity" || path == "held-identity") {
      if (path == "restore-session-identity") {
        auto req = api.restoreRequest();
        req.setToken(params.getContent().getContent());
        claimedIdentity = req.send().getCap().castAs<Identity>();
      }
      return claimedIdentity.getProfileRequest().send()
          .then([context](auto response) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        content.getBody().setBytes(response.getProfile().getDisplayName().getDefaultText().asBytes());
      });
    } else if (path == "verify-email-proof") {
      auto req = verifier.verifyEmailRequest();
      req.setTabId(params.getContent().getContent());
      req.setVerification(emailProof);
      return req.send().then([context](auto response) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        content.getBody().setBytes(response.getAddress().asBytes());
      });
    } else if (path == "email-query" || path == "exclude-email") {
      bool exclude = path == "exclude-email";
      return verifier.getIdRequest().send().then([context, exclude](auto response) mutable {
        capnp::MallocMessageBuilder message;
        auto query = message.initRoot<PowerboxDescriptor>();
        auto tags = query.initTags(exclude ? 1 : 2);
        for (auto tag: tags) {
          tag.setId(capnp::typeId<VerifiedEmail>());
          tag.initValue().initAs<VerifiedEmail::PowerboxTag>().setVerifierId(response.getId());
        }
        if (exclude) {
          query.setQuality(PowerboxDescriptor::MatchQuality::UNACCEPTABLE);
          tags[0].getValue().getAs<VerifiedEmail::PowerboxTag>().setAddress(
              kj::str(context.getParams().getContent().getContent().asChars()));
        }
        kj::VectorOutputStream buffer;
        capnp::writePackedMessage(buffer, message);
        auto content = context.getResults().initContent();
        content.setMimeType("application/octet-stream");
        content.getBody().setBytes(buffer.getArray());
      });
    } else if (path == "http-head" || path == "http-redirect") {
      bool head = path == "http-head";
      auto req = claimedHttp.getRequest();
      req.setPath(head ? "metadata" : "redirect");
      req.setIgnoreBody(head);
      return req.send().then([context, head](auto result) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        if (head) {
          KJ_REQUIRE(result.getContent().getBody().getBytes().size() == 0);
          content.getBody().setBytes(result.getContent().getETag().getValue().asBytes());
        } else {
          content.getBody().setBytes(result.getRedirect().getLocation().asBytes());
        }
      });
    } else if (path == "http-post-gzip" || path == "http-put-gzip") {
      auto sendEncoded = [&](auto req) {
        req.setPath("encoded");
        auto body = req.initContent();
        body.setMimeType("application/json");
        body.setEncoding("gzip");
        body.setContent(params.getContent().getContent());
        return req.send().then([context](auto result) mutable {
          auto content = context.getResults().initContent();
          content.getBody().setBytes(result.getContent().getBody().getBytes());
        });
      };
      if (path == "http-post-gzip") return sendEncoded(claimedHttp.postRequest());
      return sendEncoded(claimedHttp.putRequest());
    } else if (path == "claim-interface" || path == "restore-interface") {
      if (path == "claim-interface") {
        auto req = sessionContext.claimRequestRequest();
        req.setRequestToken(kj::str(params.getContent().getContent().asChars()));
        claimedInterface = req.send().getCap().castAs<IpInterface>();
      } else {
        auto req = api.restoreRequest();
        req.setToken(params.getContent().getContent());
        claimedInterface = req.send().getCap().castAs<IpInterface>();
      }
      return claimedInterface.whenResolved().then([context]() mutable {context.getResults().initNoContent();});
    } else if (path.startsWith("listen-tcp/") || path.startsWith("listen-udp/")) {
      auto number = kj::str(path.slice(strlen("listen-tcp/"))).parseAs<uint16_t>();
      if (path.startsWith("listen-tcp/")) {
        auto req = claimedInterface.listenTcpRequest();
        req.setPortNum(number);
        req.setPort(kj::heap<ListenerTcp>());
        return req.send().then([this,context](auto result) mutable {
          tcpListener = result.getHandle();
          context.getResults().initNoContent();
        });
      }
      auto req = claimedInterface.listenUdpRequest();
      req.setPortNum(number);
      req.setPort(kj::heap<ListenerUdp>());
      return req.send().then([this,context](auto result) mutable {
        udpListener = result.getHandle();
        context.getResults().initNoContent();
      });
    } else if (path == "release-listeners") {
      tcpListener = nullptr;
      udpListener = nullptr;
      context.getResults().initNoContent();
      return kj::READY_NOW;
    } else if (path == "drop-grant") {
      auto req = api.dropRequest();
      req.setToken(params.getContent().getContent());
      return req.send().then([context](auto) mutable {context.getResults().initNoContent();});
    } else if (path.startsWith("network-routing/")) {
      auto number = kj::str(path.slice(strlen("network-routing/"))).parseAs<uint16_t>();
      auto reply = kj::newPromiseAndFulfiller<kj::String>();
      UdpPort::Client relay = kj::heap<DatagramRelay>(kj::heap<DatagramEchoSink>(kj::mv(reply.fulfiller)));
      auto send = [&]() {
        auto host = claimedNetwork.getRemoteHostRequest();
        host.initAddress().setLower64(0x0000ffff7f000001ULL);
        auto port = host.send().getHost().getUdpPortRequest();
        port.setPortNum(number);
        auto req = port.send().getPort().sendRequest();
        req.setMessage("routing"_kj.asBytes());
        req.setReturnPort(relay);
        return req.send().ignoreResult();
      };
      auto first = send();
      auto second = send();
      return first.then([second = kj::mv(second)]() mutable { return kj::mv(second); }).then([reply = kj::mv(reply.promise)]() mutable {
        return kj::mv(reply);
      }).then([context](kj::String text) mutable {
        context.getResults().initContent().getBody().setBytes(text.asBytes());
      });
    } else if (path.startsWith("network-datagram/")) {
      auto host = claimedNetwork.getRemoteHostRequest();
      host.initAddress().setLower64(0x0000ffff7f000001ULL);
      auto port = host.send().getHost().getUdpPortRequest();
      port.setPortNum(kj::str(path.slice(strlen("network-datagram/"))).parseAs<uint16_t>());
      auto endpoint = port.send().getPort();
      auto send = endpoint.sendRequest();
      auto echoed = kj::newPromiseAndFulfiller<kj::String>();
      send.setMessage("datagram"_kj.asBytes());
      send.setReturnPort(kj::heap<DatagramEchoSink>(kj::mv(echoed.fulfiller)));
      return send.send().then([reply = kj::mv(echoed.promise), endpoint = kj::mv(endpoint)](auto) mutable {
        return kj::mv(reply).attach(kj::mv(endpoint));
      }).then([context](kj::String text) mutable {
        context.getResults().initContent().getBody().setBytes(text.asBytes());
      });
    } else if (path.startsWith("network-claim/") || path.startsWith("network-restore/") ||
               path.startsWith("network-connect/")) {
      if (path.startsWith("network-claim/")) {
        auto req = sessionContext.claimRequestRequest();
        req.setRequestToken(kj::str(params.getContent().getContent().asChars()));
        claimedNetwork = req.send().getCap().castAs<IpNetwork>();
      } else if (path.startsWith("network-restore/")) {
        auto req = api.restoreRequest();
        req.setToken(params.getContent().getContent());
        claimedNetwork = req.send().getCap().castAs<IpNetwork>();
      }
      auto portNum = kj::str(path.slice(KJ_ASSERT_NONNULL(path.findFirst('/')) + 1)).parseAs<uint16_t>();
      auto host = claimedNetwork.getRemoteHostByNameRequest();
      host.setAddress("127.0.0.1");
      auto port = host.send().getHost().getTcpPortRequest();
      port.setPortNum(portNum);
      auto conn = port.send().getPort().connectRequest();
      auto echoed = kj::newPromiseAndFulfiller<kj::String>();
      conn.setDownstream(kj::heap<EchoSink>(kj::mv(echoed.fulfiller)));
      auto stream = conn.send().getUpstream();
      auto write = stream.writeRequest();
      write.setData("network echo"_kj.asBytes());
      return write.send().then([stream = kj::mv(stream), reply = kj::mv(echoed.promise)]() mutable {
        return stream.doneRequest().send().then([reply = kj::mv(reply), stream = kj::mv(stream)](auto) mutable {
          return kj::mv(reply).attach(kj::mv(stream));
        });
      }).then([context](kj::String text) mutable {
        context.getResults().initContent().getBody().setBytes(text.asBytes());
      });
    } else if (path == "accept-http" || path == "held-http" || path == "restore-http") {
      if (path == "accept-http") {
        auto req = sessionContext.claimRequestRequest();
        req.setRequestToken(kj::str(params.getContent().getContent().asChars()));
        claimedHttp = req.send().getCap().castAs<WebSession>();
      } else if (path == "restore-http") {
        auto req = api.restoreRequest();
        req.setToken(params.getContent().getContent());
        claimedHttp = req.send().getCap().castAs<WebSession>();
      }
      auto req = claimedHttp.postRequest();
      req.setPath("echo");
      auto body = req.initContent();
      body.setMimeType("text/plain");
      body.setContent(kj::StringPtr("Powerbox HTTP").asBytes());
      return req.send().then([context](auto result) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        content.getBody().setBytes(result.getContent().getBody().getBytes());
      });
    } else if (path == "accept-view" || path == "held-view" || path == "restore-view") {
      if (path == "accept-view") {
        auto req = sessionContext.claimRequestRequest();
        req.setRequestToken(kj::str(params.getContent().getContent().asChars()));
        claimedView = req.send().getCap().castAs<sandstorm::UiView>();
      } else if (path == "restore-view") {
        auto req = api.restoreRequest();
        req.setToken(params.getContent().getContent());
        claimedView = req.send().getCap().castAs<sandstorm::UiView>();
      }
      return claimedView.getViewInfoRequest().send().then([context](auto info) mutable {
        KJ_REQUIRE(info.getPermissions()[0].getName() == "edit");
        auto tag = info.getMatchRequests()[0].getTags()[0];
        KJ_REQUIRE(tag.getId() == capnp::typeId<TestPowerboxCap>());
        KJ_REQUIRE(tag.getValue().template getAs<TestPowerboxCap::PowerboxTag>().getS() == "foo");
        KJ_REQUIRE(info.getAppTitle().getDefaultText() == "Sandstorm Test App");
        bool denied = info.getDeniedPermissions()[0];
        return info.getGrainIcon().getUrlRequest().send().then([context, denied](auto icon) mutable {
          KJ_REQUIRE(icon.getHostPath().size() > 0);
          auto content = context.getResults().initContent();
          content.setMimeType("text/plain");
          content.getBody().setBytes(kj::StringPtr(denied ? "restricted" : "full").asBytes());
        });
      });
    } else if (path == "restore-email-proof") {
      auto req = api.restoreRequest();
      req.setToken(params.getContent().getContent());
      emailProof = req.send().getCap().castAs<VerifiedEmail>();
      return emailProof.whenResolved().then([context]() mutable { context.getResults().initNoContent(); });
    } else if (path == "read-verifier" || path == "restore-verifier") {
      if (path == "restore-verifier") {
        auto req = api.restoreRequest();
        req.setToken(params.getContent().getContent());
        verifier = req.send().getCap().castAs<EmailVerifier>();
      }
      return verifier.getIdRequest().send().then([context](auto response) mutable {
        auto content = context.getResults().initContent();
        content.setMimeType("text/plain");
        content.getBody().setBytes(response.getId());
      });
    } else if (path == "accept" || path == "accept-identity" || path == "accept-verifier" || path == "accept-email-proof") {
      // Accept capability from powerbox request. Call read() and return the text.
      auto req = sessionContext.claimRequestRequest();
      req.setRequestToken(
          kj::str(context.getParams().getContent().getContent().asChars()));
      if (path == "accept-verifier" || path == "accept-email-proof") {
        bool isProof = path == "accept-email-proof";
        return req.send().then([this, context, isProof](auto response) mutable {
          if (isProof) {
            emailProof = response.getCap().template castAs<VerifiedEmail>();
          } else {
            verifier = response.getCap().template castAs<EmailVerifier>();
          }
          auto content = context.getResults().initContent();
          content.setMimeType("text/plain");
          content.getBody().setBytes(kj::StringPtr("claimed").asBytes());
        });
      }
      if (path == "accept-identity") {
        claimedIdentity = req.send().getCap().castAs<Identity>();
        return claimedIdentity.getProfileRequest().send()
            .then([context](auto response) mutable {
          auto content = context.getResults().initContent();
          content.setMimeType("text/plain");
          content.getBody().setBytes(response.getProfile().getDisplayName().getDefaultText().asBytes());
        });
      }
      claimedObject = req.send().getCap().castAs<TestPowerboxCap>();
      return claimedObject.readRequest().send()
          .then([context](auto response) mutable -> void {
        auto httpResponse = context.getResults().initContent();
        httpResponse.setMimeType("text/plain");
        httpResponse.getBody().setBytes(response.getText().asBytes());
      });
    } else if(path == "test-system-api") {
      testSystemApi();
      return kj::READY_NOW;
    } else if (path == "scheduled-callback-saves") {
      auto count = kj::str(scheduledCallbackSaves);
      context.getResults().initContent().getBody().setBytes(count.asBytes());
      return kj::READY_NOW;
    } else if(path == "schedule") {
      context.getResults().initNoContent();
      // Put the extra headers in a map, so we can easily look for specific ones:
      auto headers = params.getContext().getAdditionalHeaders();
      auto len = headers.size();
      std::map<kj::StringPtr, kj::StringPtr> headerMap;
      for(size_t i = 0; i < len; i++) {
        auto elem = headers[i];
        headerMap[elem.getName()] = elem.getValue();
      }

      auto oneShot = headerMap["x-sandstorm-app-test-schedule-oneshot"] == "true";
      auto period = headerMap["x-sandstorm-app-test-schedule-period"];
      auto cancel = headerMap["x-sandstorm-app-test-schedule-should-cancel"] == "true";
      auto refStr = headerMap["x-sandstorm-app-test-schedule-refstr"];
      auto req = api.scheduleRequest();
      req.initName().setDefaultText(refStr);
      req.setCallback(kj::heap<ScheduledJobCallbackImpl>(kj::heapString(refStr), cancel, api));
      auto sched = req.getSchedule();
      if(oneShot) {
        struct timeval tv;
        KJ_SYSCALL(gettimeofday(&tv, nullptr));
        // Leave time for registration. The cold-activity fixture explicitly makes
        // its job due after the supervisor restarts.
        uint64_t when = tv.tv_sec + (refStr == "cold-activity" ? 86400 : 30);
        when *= 1000000000; // Convert to nanoseconds.

        auto os = sched.initOneShot();
        os.setWhen(when);
        os.setSlack(MINIMUM_SCHEDULING_SLACK);
      } else if(period == "hourly") {
        sched.setPeriodic(SchedulingPeriod::HOURLY);
      } else {
        KJ_UNIMPLEMENTED("Only hourly jobs are supported by the test app");
      }
      return req.send().ignoreResult();
    } else {
      KJ_FAIL_REQUIRE("unknown post path", path);
    }
  }

private:
  bool isPowerboxRequest;
  kj::String apiDetails;
  bool canEdit;
  kj::String visitor;
  sandstorm::Identity::Client identity;
  TestPowerboxCap::Client claimedObject = nullptr;
  IpInterface::Client claimedInterface = nullptr;
  Handle::Client wakeLock = nullptr;
  Handle::Client tcpListener = nullptr;
  Handle::Client udpListener = nullptr;
  IpNetwork::Client claimedNetwork = nullptr;
  sandstorm::WebSession::Client claimedHttp = nullptr;
  sandstorm::OngoingNotification::Client wakeCallback = nullptr;
  kj::Own<kj::PromiseFulfiller<void>> wakeCancelReply;
  sandstorm::UiView::Client claimedView = nullptr;
  sandstorm::Identity::Client claimedIdentity = nullptr;
  sandstorm::SessionContext::Client sessionContext;
  VerifiedEmail::Client emailProof = nullptr;
  EmailVerifier::Client verifier = nullptr;
  sandstorm::SandstormApi<>::Client& api;
  capnp::TwoPartyVatNetwork::Connection& conn;
  kj::Timer& timer;
  Handle::Client& claimedHandle;
  SessionContext::Client& retainedContext;
};

// =======================================================================================

class IncomingEmail final: public HackEmailSession::Server {
public:
  explicit IncomingEmail(HackSessionContext::Client context): context(kj::mv(context)) {}

  kj::Promise<void> send(SendContext call) override {
    auto mail = call.getParams().getEmail();
    KJ_REQUIRE(mail.getSubject() == "Incoming mail");
    KJ_REQUIRE(mail.getFrom().getAddress() == "sender@example.test");
    KJ_REQUIRE(mail.getTo().size() == 1);
    KJ_REQUIRE(mail.getText().startsWith(".First line"_kj));
    KJ_REQUIRE(mail.getAttachments().size() == 1);
    KJ_REQUIRE(mail.getAttachments()[0].getContent().asChars() == "attachment contents"_kj);
    auto id = kj::str(mail.getMessageId(), "\n");
    return context.getPublicIdRequest().send().then([id = kj::mv(id)](auto result) {
      KJ_REQUIRE(result.getPublicId().size() > 0);
      auto file = raiiOpen("/var/delivered-mail", O_WRONLY | O_CREAT | O_APPEND);
      kj::FdOutputStream(file.get()).write(id.begin(), id.size());
    });
  }
private:
  HackSessionContext::Client context;
};

class UiViewImpl final: public sandstorm::MainView<ObjectId>::Server {
public:

  UiViewImpl(kj::Promise<sandstorm::SandstormApi<>::Client> api,
             capnp::TwoPartyVatNetwork::Connection& conn, kj::Timer& timer)
  : api(kj::mv(api)),
    conn(conn), timer(timer) {}

  kj::Promise<void> getViewInfo(GetViewInfoContext context) override {
    auto viewInfo = context.initResults();

    auto edit = viewInfo.initPermissions(1)[0];
    edit.setName("edit");
    edit.initTitle().setDefaultText("Edit");

    if (access("/var/enable-sharing-roles", F_OK) == 0) {
      auto editor = viewInfo.initRoles(1)[0];
      editor.initTitle().setDefaultText("Can read and write");
      editor.initPermissions(1).set(0, true);
      editor.setDefault(true);
    }

    auto events = viewInfo.initEventTypes(4);
    events[0].setName("backgroundMessage");
    events[0].initVerbPhrase().setDefaultText("posted a message");
    events[0].setNotifySubscribers(true);
    events[0].setAutoSubscribeToGrain(true);
    events[0].setAutoSubscribeToThread(true);
    events[1].setName("backgroundMention");
    events[1].initVerbPhrase().setDefaultText("mentioned someone");
    events[1].initRequiredPermission().setExplicitList();
    events[1].setSuppressUnread(true);
    events[2].setObsolete(true);
    events[3].setName("threadOnly");
    events[3].setAutoSubscribeToThread(true);

    auto descriptor = viewInfo.initMatchRequests(1)[0];
    auto tag = descriptor.initTags(1)[0];
    tag.setId(capnp::typeId<TestPowerboxCap>());
    tag.initValue().setAs<TestPowerboxCap::PowerboxTag>(TEST_TAG);

    // The packaged test observes removal of its one-shot marker before
    // changing the grant. The supervisor stays responsive throughout.
    if (unlink("/var/stall-next-view-info") == 0) {
      return timer.afterDelay(30 * kj::SECONDS);
    }
    return kj::READY_NOW;
  }

  kj::Promise<void> newSession(NewSessionContext context) override {
    auto params = context.getParams();

    if (params.getSessionType() == capnp::typeId<HackEmailSession>()) {
      context.getResults().setSession(kj::heap<IncomingEmail>(params.getContext().castAs<HackSessionContext>()));
      return kj::READY_NOW;
    }
    kj::String apiDetails;
    if (params.getSessionType() == capnp::typeId<ApiSession>()) {
      // Exercise native API parameters when the client opts into address passthrough.
      // Otherwise exercise fallback for an app which only speaks WebSession.
      auto apiParams = params.getSessionParams().getAs<ApiSession::Params>();
      KJ_REQUIRE(apiParams.hasRemoteAddress(), "Unsupported session type.");
      auto address = apiParams.getRemoteAddress();
      apiDetails = kj::str(address.getUpper64(), "/", address.getLower64(), "/",
                           kj::encodeHex(params.getTabId()));
    } else {
      KJ_REQUIRE(params.getSessionType() == capnp::typeId<WebSession>(), "Unsupported session type.");
    }
    context.getResults().setSession(
        kj::heap<WebSessionImpl>(params.getUserInfo(), params.getContext(), api, conn,
                                 timer, claimedHandle, retainedContext, false, kj::mv(apiDetails)));

    return kj::READY_NOW;
  }

  kj::Promise<void> newRequestSession(NewRequestSessionContext context) override {
    auto params = context.getParams();

    KJ_REQUIRE(params.getSessionType() == capnp::typeId<sandstorm::WebSession>(),
               "Unsupported session type.");

    context.getResults().setSession(
        kj::heap<WebSessionImpl>(params.getUserInfo(), params.getContext(),
                                 api, conn, timer, claimedHandle, retainedContext,
                                 true));

    return kj::READY_NOW;
  }

  kj::Promise<void> restore(RestoreContext context) override {
    auto objId = context.getParams().getObjectId();
    switch(objId.which()) {
      case ObjectId::TEXT:
        if (objId.getText() == "fixture-empty-restore") return kj::READY_NOW;
        KJ_REQUIRE(objId.getText() != "fixture-rejected-restore", "Fixture rejected restore");
        context.getResults().setCap(kj::heap<TestPowerboxCapImpl>(
            kj::str(objId.getText())
        ));
        break;
      case ObjectId::SCHEDULED_CALLBACK:
        {
          auto sc = objId.getScheduledCallback();
          context.getResults().setCap(kj::heap<ScheduledJobCallbackImpl>(
              kj::heapString(sc.getRefStr()), sc.getShouldCancel(), api));
          break;
        }
      default:
        KJ_UNIMPLEMENTED("Unsupported ObjectID type. This shouldn't happen!");
    }
    return kj::READY_NOW;
  }
private:
  Handle::Client claimedHandle = nullptr;
  SessionContext::Client retainedContext = nullptr;
  sandstorm::SandstormApi<>::Client api;
  capnp::TwoPartyVatNetwork::Connection& conn;
  kj::Timer& timer;
};

// =======================================================================================

class ServerMain {
public:
  ServerMain(kj::ProcessContext& context): context(context), ioContext(kj::setupAsyncIo()) {}

  kj::MainFunc getMain() {
    return kj::MainBuilder(context, "Sandstorm Thin Server",
                           "Intended to be run as the root process of a Sandstorm app.")
        .callAfterParsing(KJ_BIND_METHOD(*this, run))
        .build();
  }

  kj::MainBuilder::Validity run() {
    KJ_SYSCALL_HANDLE_ERRORS(mkdir("/var/www", 0700)) {
      case EEXIST:
        break;
      default:
        KJ_FAIL_ASSERT("Failed to create /var/www");
    }
    {
      // Check if file already exists with shutdown content - don't overwrite if so
      bool shouldWrite = true;
      KJ_IF_MAYBE(existingFd, raiiOpenIfExists("/var/www/index.html", O_RDONLY)) {
        char buf[128];
        ssize_t n = read(existingFd->get(), buf, sizeof(buf) - 1);
        if (n > 0) {
          buf[n] = '\0';
          if (strstr(buf, "Shutdown success") != nullptr) {
            shouldWrite = false;
          }
        }
      }
      if (shouldWrite) {
        auto staticFd = raiiOpen("/var/www/index.html", O_RDWR|O_CREAT|O_TRUNC);
        auto data = TEST_STATIC_HTML.get();
        KJ_SYSCALL(write(staticFd.get(), data.begin(), data.size()));
      }
    }

    // Set up RPC on file descriptor 3.
    auto stream = ioContext.lowLevelProvider->wrapSocketFd(3);
    capnp::TwoPartyVatNetwork network(*stream, capnp::rpc::twoparty::Side::CLIENT);
    capnp::MallocMessageBuilder message;
    auto vatId = message.getRoot<capnp::rpc::twoparty::VatId>();
    vatId.setSide(capnp::rpc::twoparty::Side::SERVER);
    auto conn = network.connect(vatId);
    auto pf = kj::newPromiseAndFulfiller<sandstorm::SandstormApi<>::Client>();

    KJ_IF_MAYBE(c, conn) {
      auto rpcSystem = capnp::makeRpcServer(network, kj::heap<UiViewImpl>(kj::mv(pf.promise), **c, ioContext.provider->getTimer()));
      {
        sandstorm::SandstormApi<>::Client api =
            rpcSystem.bootstrap(vatId).castAs<sandstorm::SandstormApi<>>();
        pf.fulfiller->fulfill(kj::mv(api));
      }
      kj::NEVER_DONE.wait(ioContext.waitScope);
    } else {
      KJ_FAIL_ASSERT("Returned connection was null");
    }
  }

private:
  kj::ProcessContext& context;
  kj::AsyncIoContext ioContext;
};

}  // anonymous namespace
}  // namespace testapp
}  // namespace sandstorm

KJ_MAIN(sandstorm::testapp::ServerMain)
