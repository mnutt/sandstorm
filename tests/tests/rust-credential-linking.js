"use strict";
const utils = require('../utils');
module.exports['Native credential verification boundary'] = function (browser) {
  browser.loginDevAccount().timeouts('script', 30000);
  utils.callMeteorTestMethod(browser, 'testRustOAuth');
  utils.callMeteorTestMethod(browser, 'testRustSaml');
  utils.callMeteorTestMethod(browser, 'testRegressionEmailCredentialLinkAwaitsFailure');
  browser.end();
};
