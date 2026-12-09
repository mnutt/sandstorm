"use strict";

const { medium_wait } = require("../utils");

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
      return document.querySelector(".api-methods pre").textContent.includes("\n  path: Text,\n");
    }, [], function (result) {
      browser.assert.equal(result.value, true, "long signatures indent each argument on a separate line");
    })
    .click(".toggle-methods")
    .waitForElementNotPresent(".api-methods", medium_wait)
    .clearValue(search)
    .setValue(search, "IpNetwork")
    .assert.textContains(".advertised-apis p", "No advertised APIs match")
    .click(".advertised-apis .refresh")
    .waitForElementPresent(".advertised-apis .refresh:enabled", medium_wait)
    .assert.textContains(".advertised-apis p", "No advertised APIs match");
};

module.exports["Admins can inspect shell network capabilities"] = function (browser) {
  browser.loginDevAccount(null, true)
    .url(browser.launch_url + "/grain#advertised-apis")
    .waitForElementVisible(".advertised-apis input", medium_wait)
    .setValue(".advertised-apis input", "IpNetwork")
    .waitForElementVisible(".advertised-apis .toggle-methods", medium_wait)
    .assert.textContains(".advertised-apis .toggle-methods", "IpNetwork")
    .assert.textContains(".api-table tbody", "encryption: Encryption")
    .assert.not.elementPresent(".api-table .provider a")
    .assert.textContains("button.view-grains-list", "View grains list")
    .click("button.view-grains-list")
    .waitForElementVisible("a[href$='#advertised-apis']", medium_wait);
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
