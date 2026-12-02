#include "maildir.h"
#include <capnp/message.h>
#include <kj/debug.h>

int main(int argc, char** argv) {
  KJ_REQUIRE(argc == 3);
  capnp::MallocMessageBuilder message;
  auto email = message.initRoot<sandstorm::EmailMessage>();
  auto kind = kj::StringPtr(argv[2]);
  if (kind == "empty") {
    email.setMessageId("<empty@example.test>");
    email.initAttachments(1)[0].setContentId("<empty-file@example.test>");
  } else {
    email.setText("Plain text\nsecond line");
  }
  if (kind == "multipart") {
    email.setDate(1704067200000000000);
    email.setSubject("Collection update");
    email.getFrom().setName("River, \"Jay\" \\ West");
    email.getFrom().setAddress("jay@example.test");
    auto to = email.initTo(2);
    to[0].setAddress("alex@example.test");
    to[1].setAddress("rory@example.test");
    email.getReplyTo().setAddress("reply@example.test");
    email.setMessageId("current@example.test");
    auto references = email.initReferences(2);
    references.set(0, "<first@example.test>");
    references.set(1, "second@example.test");
    email.initInReplyTo(1).set(0, "<second@example.test>");
    email.setHtml("<img src=\"cid:logo@example.test\">");
    auto files = email.initAttachments(2);
    files[0].setContentType("application/octet-stream");
    files[0].setContentDisposition("attachment;\n\tfilename=\"annual, report.bin\"");
    auto data = files[0].initContent(8000);
    for (auto i: kj::indices(data)) data[i] = i;
    files[1].setContentDisposition("Inline; filename=\"logo.png\"");
    files[1].setContentType("image/png");
    files[1].setContentId("logo@example.test");
    files[1].setContent(kj::StringPtr("image bytes").asBytes());
  }
  try {
    sandstorm::deliverToMaildir(argv[1], email);
  } catch (const kj::Exception& e) {
    KJ_LOG(ERROR, e);
    return 1;
  }
}
