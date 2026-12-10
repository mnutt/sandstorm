"use strict";

const { medium_wait } = require("../utils");

function newestColumnInView() {
  return this.driver.executeScript(function () {
    const strip = document.querySelector(".type-columns");
    return Math.abs(strip.lastElementChild.getBoundingClientRect().right - strip.getBoundingClientRect().right) <= 1;
  });
}

module.exports["Browse shell-provided APIs from Grains"] = function (browser) {
  const search = ".advertised-apis input[type=search]";
  browser.loginDevAccount()
    .url(browser.launch_url + "/grain")
    .waitForElementVisible("a[href$='#advertised-apis']", medium_wait)
    .click("a[href$='#advertised-apis']")
    .waitForElementVisible(search, medium_wait)
    .setValue(search, "canonicalUrl")
    .waitForElementVisible(".advertised-apis .toggle-methods", medium_wait)
    .assert.textContains(".advertised-apis .toggle-methods", "ApiSession")
    .assert.textContains(".advertised-apis .provider", "Sandstorm shell")
    .assert.textContains(".api-table tbody", "canonicalUrl: Text")
    .assert.not.elementPresent(".api-methods")
    .click(".advertised-apis .toggle-methods")
    .waitForElementVisible(".api-methods .schema-method", medium_wait)
    .assert.textContains(".api-methods .schema-method", "get")
    .assert.textContains(".api-methods .schema-field", "path")
    .assert.textContains(".api-methods .schema-type", "Text")
    .execute(function () {
      return Array.from(document.querySelectorAll(".api-methods pre"))
          .some(method => method.textContent.includes("\n  path: Text,\n"));
    }, [], function (result) {
      browser.assert.equal(result.value, true, "long signatures indent each argument on a separate line");
    })
    .execute(function () {
      const opener = document.querySelector(".api-methods .schema-type-link");
      opener.scrollIntoView({ block: "center" });
      window.openerTop = opener.getBoundingClientRect().top;
    })
    .click(".api-methods .schema-type-link")
    .waitForElementVisible("dialog[open]", medium_wait)
    .assert.textContains(".type-inspector h2", "ApiSession.get(context)")
    .assert.textContains(".type-column h3", "struct Context")
    .assert.textContains(".type-column", "cookies: List(KeyValue)")
    .click(".type-column button[data-label='eTagPrecondition']")
    .assert.attributeEquals(".type-column button[data-label='eTagPrecondition']", "aria-current", "true")
    .click(".type-column button[data-label='matchesOneOf']")
    .assert.textContains(".type-column:last-child h3", "struct ETag")
    .waitUntil(newestColumnInView, medium_wait)
    .execute(function () {
      const strip = document.querySelector(".type-columns");
      const columns = strip.querySelectorAll(".type-column");
      return columns.length === 3 && strip.scrollLeft > 0 &&
          Math.abs(columns[2].getBoundingClientRect().right - strip.getBoundingClientRect().right) <= 1 &&
          columns[1].getBoundingClientRect().left >= strip.getBoundingClientRect().left - 1;
    }, [], function (result) {
      browser.assert.equal(result.value, true, "the newest definition and its parent are visible together");
    })
    .click(".type-column button[data-label='responseStream']")
    .assert.textContains(".type-column:nth-child(2) h3", "interface ByteStream")
    .assert.not.elementPresent(".type-column:nth-child(3)")
    .assert.attributeEquals(".type-inspector .close-type", "aria-label", "Close definition")
    .click(".type-inspector .close-type")
    .waitForElementNotPresent("dialog.type-inspector", medium_wait)
    .execute(function () {
      const opener = document.querySelector(".api-methods .schema-type-link");
      return document.activeElement === opener && Math.abs(opener.getBoundingClientRect().top - window.openerTop) <= 1;
    }, [], function (result) {
      browser.assert.equal(result.value, true, "closing restores focus and preserves the method list position");
    })
    .click(".api-methods button[data-label='get() -> Response']")
    .assert.textContains(".type-inspector h2", "ApiSession.get() -> Response")
    .assert.textContains(".type-column h3", "struct Response")
    .assert.textContains(".type-column", "union {")
    .click(".type-column button[data-label='content']")
    .assert.textContains(".type-column:last-child", "statusCode: SuccessCode")
    .click(".type-inspector .close-type")
    .waitForElementNotPresent("dialog.type-inspector", medium_wait)
    .click(".toggle-methods")
    .waitForElementNotPresent(".api-methods", medium_wait)
    .clearValue(search)
    .setValue(search, "IpNetwork")
    .assert.textContains(".advertised-apis p", "No advertised APIs match")
    .click(".advertised-apis .refresh")
    .waitForElementPresent(".advertised-apis .refresh:enabled", medium_wait)
    .assert.textContains(".advertised-apis p", "No advertised APIs match");
};

module.exports["Narrow screens show one definition at a time"] = function (browser) {
  browser.loginDevAccount()
    .resizeWindow(480, 800)
    .url(browser.launch_url + "/grain#advertised-apis")
    .waitForElementVisible(".advertised-apis input", medium_wait)
    .setValue(".advertised-apis input", "canonicalUrl")
    .click(".toggle-methods")
    .click(".api-methods .schema-type-link")
    .click(".type-column button[data-label='cookies']")
    .waitUntil(newestColumnInView, medium_wait)
    .assert.textContains(".type-column:last-child h3", "struct KeyValue")
    .click(".type-inspector .back-type")
    .assert.textContains(".type-column:last-child h3", "struct Context")
    .assert.not.elementPresent(".type-inspector .back-type")
    .sendKeys(".type-inspector .close-type", browser.Keys.ESCAPE)
    .waitForElementNotPresent("dialog.type-inspector", medium_wait);
};

module.exports["Admins can inspect shell network capabilities"] = function (browser) {
  browser.loginDevAccount(null, true)
    .url(browser.launch_url + "/grain#advertised-apis")
    .waitForElementVisible(".advertised-apis input", medium_wait)
    .setValue(".advertised-apis input", "IpNetwork")
    .waitForElementVisible(".advertised-apis .toggle-methods", medium_wait)
    .assert.textContains(".advertised-apis .toggle-methods", "IpNetwork")
    .assert.textContains(".api-table tbody", "encryption: Encryption")
    .click(".api-table button[data-label='encryption']")
    .assert.textContains(".type-inspector h2", "IpNetwork.encryption")
    .assert.textContains(".type-column", "tls: Void")
    .click(".type-inspector h2")
    .assert.visible(".type-inspector")
    .perform(async function () {
      await this.driver.actions().move({ x: 2, y: 2 }).click().perform();
    })
    .waitForElementNotPresent(".type-inspector", medium_wait)
    .assert.not.elementPresent(".api-table .provider a")
    .assert.textContains("button.view-grains-list", "View grains list")
    .click("button.view-grains-list")
    .waitForElementVisible("a[href$='#advertised-apis']", medium_wait);
};

module.exports["A live grain links its offers to the schema of its running package"] = function (browser) {
  browser.loginDevAccount()
    .uploadTestApp()
    .grainFrame()
    .waitForElementPresent("#do-powerbox-request", medium_wait)
    .frameParent()
    .url(browser.launch_url + "/grain#advertised-apis")
    .waitForElementVisible(".advertised-apis input", medium_wait)
    .setValue(".advertised-apis input", "TestPowerboxCap")
    .waitForElementVisible(".api-table .provider a", medium_wait)
    .assert.textContains(".api-table .provider a", "Sandstorm Test App")
    .click(".api-table .toggle-methods")
    .assert.textContains(".api-methods", "read() -> (text: Text)")
    .clearValue(".advertised-apis input")
    .setValue(".advertised-apis input", "newSession")
    .assert.textEquals(".api-table .toggle-methods", "UiView")
    .assert.attributeEquals(".api-table .toggle-methods", "aria-expanded", "false")
    .click(".api-table .toggle-methods")
    .waitForElementVisible(".api-methods button[data-label='newSession(context)']", medium_wait)
    .click(".api-methods button[data-label='newSession(context)']")
    .assert.textContains(".type-column", "Assignable(List(Bool)).Getter")
    .click(".type-column button[data-label='getSharedPermissions(var)']:last-of-type")
    .assert.textContains(".type-column:last-child h3", "interface Getter")
    .assert.textContains(".type-column:last-child", "get() -> (value: T)");
};

module.exports["A grain provider links to the grain independently of the method disclosure"] = function (browser) {
  browser.loginDevAccount()
    .url(browser.launch_url + "/grain#advertised-apis")
    .waitForElementVisible(".api-table", medium_wait)
    .execute(function () {
      const table = document.querySelector(".api-table");
      const { Blaze } = window.Package.blaze;
      const { Template } = window.Package.templating;
      const tags = [
        { id: "0x1", name: "Reader", methods: ["read() -> (text: Text)"] },
        { id: "0x2", name: "Writer", methods: ["write(text: Text) -> ()"] },
      ];
      Blaze.renderWithData(Template.advertisedApiOffer, {
        row: { grainId: "sample-grain", provider: "Example grain", tags, multipleTags: true },
        columns: {}, width: 2,
      }, table);
    })
    .waitForElementVisible(".provider a", medium_wait)
    .assert.textContains(".provider a", "Example grain")
    .assert.attributeContains(".provider a", "href", "/grain/sample-grain")
    .assert.cssProperty(".provider a", "font-weight", "400")
    .click("tbody:has(.provider a) button[data-index='1']")
    .assert.textContains(".api-methods .schema-method", "write")
    .assert.not.textContains(".api-methods", "read()")
    .assert.visible(".provider a");
};
