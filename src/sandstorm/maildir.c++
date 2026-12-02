// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2014 Sandstorm Development Group, Inc. and contributors
// All rights reserved.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

#include "maildir.h"
#include "util.h"
#include <kj/debug.h>
#include <kj/encoding.h>
#include <kj/io.h>
#include <fcntl.h>
#include <strings.h>
#include <time.h>
#include <unistd.h>

namespace sandstorm {
namespace {

kj::String formatAddress(EmailAddress::Reader email) {
  if (email.getName().size() == 0) return kj::str(email.getAddress());
  kj::Vector<char> quoted;
  for (char c: email.getName()) {
    if (c == '"' || c == '\\') quoted.add('\\');
    quoted.add(c);
  }
  return kj::str('"', quoted.asPtr(), "\" <", email.getAddress(), ">");
}

kj::String messageId(kj::StringPtr id) {
  if (id.size() == 0) return kj::str();
  if (id.startsWith("<") && id.endsWith(">")) return kj::str(id);
  return kj::str('<', id, '>');
}

bool isInline(EmailAttachment::Reader attachment) {
  auto disposition = attachment.getContentDisposition();
  if (disposition.size() == 0) return attachment.getContentId().size() > 0;
  size_t start = 0;
  while (start < disposition.size() && (disposition[start] == ' ' || disposition[start] == '\t')) {
    ++start;
  }
  size_t end = start;
  while (end < disposition.size() && disposition[end] != ';' && disposition[end] != ' ' &&
         disposition[end] != '\t' && disposition[end] != '\r' && disposition[end] != '\n') ++end;
  return disposition.slice(start, end).size() == 6 &&
      strncasecmp(disposition.begin() + start, "inline", 6) == 0;
}

class MimeWriter {
public:
  explicit MimeWriter(kj::OutputStream& out): out(out) {}

  void header(kj::StringPtr name, kj::StringPtr value) {
    if (value.size() == 0) return;
    // Preserve legal continuation lines, including the LF-only filename folding used by Meteor.
    write(name);
    write(": ");
    size_t start = 0;
    for (size_t i = 0; i < value.size(); ++i) {
      if (value[i] == '\r' || value[i] == '\n') {
        out.write(value.begin() + start, i - start);
        if (value[i] == '\r') {
          KJ_REQUIRE(i + 1 < value.size() && value[i + 1] == '\n', "invalid mail header", name);
          ++i;
        }
        start = i + 1;
        KJ_REQUIRE(start < value.size() && (value[start] == ' ' || value[start] == '\t'),
                   "invalid mail header continuation", name);
        write("\r\n");
      } else {
        auto c = static_cast<unsigned char>(value[i]);
        KJ_REQUIRE((c >= 32 && c != 127) || c == '\t',
                   "invalid mail header character", name);
      }
    }
    write(value.slice(start));
    write("\r\n");
  }

  void addresses(kj::StringPtr name, capnp::List<EmailAddress>::Reader values) {
    header(name, kj::strArray(KJ_MAP(address, values) { return formatAddress(address); }, ",\r\n "));
  }

  void ids(kj::StringPtr name, capnp::List<capnp::Text>::Reader values) {
    header(name, kj::strArray(KJ_MAP(id, values) { return messageId(id); }, "\r\n "));
  }

  void multipart(kj::StringPtr type, kj::StringPtr boundary, kj::StringPtr rootType = "") {
    auto root = rootType.size() ? kj::str("; type=\"", rootType, "\"") : kj::str();
    header("Content-Type", kj::str("multipart/", type, "; boundary=\"", boundary, "\"", root));
    write("\r\n");
  }

  void boundary(kj::StringPtr value, bool last = false) {
    write(kj::str("--", value, last ? "--\r\n" : "\r\n"));
  }

  void part(kj::StringPtr type, kj::ArrayPtr<const kj::byte> bytes) {
    header("Content-Type", type);
    header("Content-Transfer-Encoding", "base64");
    write("\r\n");
    // Encode in line-aligned blocks to bound temporary memory for larger attachments.
    while (bytes.size() > 0) {
      size_t n = kj::min(bytes.size(), 57u * 128);
      auto encoded = kj::encodeBase64(bytes.slice(0, n));
      for (size_t i = 0; i < encoded.size(); i += 76) {
        out.write(encoded.begin() + i, kj::min(encoded.size() - i, 76u));
        write("\r\n");
      }
      bytes = bytes.slice(n, bytes.size());
    }
    // A multipart delimiter consumes the preceding CRLF, even for a zero-byte part.
    write("\r\n");
  }

  void attachment(EmailAttachment::Reader file) {
    auto disposition = file.getContentDisposition();
    header("Content-Disposition", disposition.size() ? kj::StringPtr(disposition)
           : isInline(file) ? "inline" : "attachment");
    header("Content-ID", messageId(file.getContentId()));
    auto type = file.getContentType();
    part(type.size() ? kj::StringPtr(type) : "application/octet-stream", file.getContent());
  }

private:
  kj::OutputStream& out;
  void write(kj::StringPtr value) { out.write(value.begin(), value.size()); }
};

void serialize(kj::OutputStream& stream, kj::StringPtr id, EmailMessage::Reader email) {
  MimeWriter mail(stream);
  time_t seconds = email.getDate() / 1000000000;
  struct tm tm;
  char date[40];
  KJ_REQUIRE(gmtime_r(&seconds, &tm) != nullptr);
  KJ_REQUIRE(strftime(date, sizeof(date), "%a, %d %b %Y %H:%M:%S +0000", &tm) > 0);
  mail.header("Date", date);
  mail.header("From", formatAddress(email.getFrom()));
  mail.header("Reply-To", formatAddress(email.getReplyTo()));
  mail.addresses("To", email.getTo());
  mail.addresses("Cc", email.getCc());
  mail.addresses("Bcc", email.getBcc());
  mail.header("Subject", email.getSubject());
  mail.header("Message-ID", messageId(email.getMessageId()));
  mail.ids("References", email.getReferences());
  mail.ids("In-Reply-To", email.getInReplyTo());
  mail.header("MIME-Version", "1.0");

  auto files = email.getAttachments();
  size_t inlineCount = 0;
  for (auto file: files) if (isInline(file)) ++inlineCount;
  auto mixed = kj::str(id, "-mixed");
  auto alternative = kj::str(id, "-alternative");
  auto related = kj::str(id, "-related");
  if (inlineCount < files.size()) {
    mail.multipart("mixed", mixed);
    mail.boundary(mixed);
  }
  if (email.hasText() && email.hasHtml()) {
    mail.multipart("alternative", alternative);
    mail.boundary(alternative);
    mail.part("text/plain; charset=UTF-8", email.getText().asBytes());
    mail.boundary(alternative);
  }
  if (inlineCount > 0) {
    mail.multipart("related", related, email.hasHtml() ? "text/html" : "text/plain");
    mail.boundary(related);
  }
  if (email.hasHtml()) {
    mail.part("text/html; charset=UTF-8", email.getHtml().asBytes());
  } else {
    mail.part("text/plain; charset=UTF-8", email.getText().asBytes());
  }
  if (inlineCount > 0) {
    for (auto file: files) {
      if (isInline(file)) {
        mail.boundary(related);
        mail.attachment(file);
      }
    }
    mail.boundary(related, true);
  }
  if (email.hasText() && email.hasHtml()) mail.boundary(alternative, true);
  if (inlineCount < files.size()) {
    for (auto file: files) {
      if (!isInline(file)) {
        mail.boundary(mixed);
        mail.attachment(file);
      }
    }
    mail.boundary(mixed, true);
  }
}

}  // namespace

void deliverToMaildir(kj::StringPtr directory, EmailMessage::Reader email) {
  kj::byte random[16];
  kj::FdInputStream(raiiOpen("/dev/urandom", O_RDONLY)).read(random, sizeof(random));
  auto id = kj::encodeHex(random);
  auto tmp = kj::str(directory, "/tmp/_", id);
  auto final = kj::str(directory, "/new/_", id);
  auto fd = raiiOpen(tmp, O_CREAT | O_EXCL | O_WRONLY, 0600);
  KJ_ON_SCOPE_FAILURE(KJ_SYSCALL(unlink(tmp.cStr())));
  {
    kj::FdOutputStream file(fd.get());
    kj::BufferedOutputStreamWrapper out(file);
    serialize(out, id, email);
  }
  fd = nullptr;
  KJ_SYSCALL(rename(tmp.cStr(), final.cStr()));
}

}  // namespace sandstorm
