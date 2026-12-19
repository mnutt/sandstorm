# Sandstorm

Sandstorm is a self-hostable web productivity suite. It's implemented as a security-hardened web app package manager. Sandstorm makes it easy to run your own server.

Use Sandstorm to install apps to create [documents](https://apps.sandstorm.org/app/h37dm17aa89yrd8zuqpdn36p6zntumtv08fjpu8a8zrte7q1cn60),
[spreadsheets](https://apps.sandstorm.org/app/a0n6hwm32zjsrzes8gnjg734dh6jwt7x83xdgytspe761pe2asw0), [blogs](https://apps.sandstorm.org/app/aax9j672p6z8n7nyupzvj2nmumeqd4upa0f7mgu8gprwmy53x04h),
[git repos](https://apps.sandstorm.org/app/zx9d3pt0fjh4uqrprjftgpqfwgzp6y2ena6098ug3ctv37uv6kfh), [task lists](https://apps.sandstorm.org/app/m86q05rdvj14yvn78ghaxynqz7u2svw6rnttptxx49g1785cdv1h), and
[more](https://apps.sandstorm.org/) as easily as you'd install apps on your
phone.

Sandstorm is open source and can be installed on any x86-64 Linux
system.

* Read more at: https://sandstorm.org/
* Try the demo: https://demo.sandstorm.io/
* Documentation available at: https://docs.sandstorm.org/

## Installing

See [installation instructions in the Sandstorm documentation](https://docs.sandstorm.org/en/latest/install/).

## Using Sandstorm

See [the overview in the Sandstorm documentation](https://docs.sandstorm.org/en/latest/using/).

## How It Works

See [how it works](https://sandstorm.org/how-it-works) and [security practices](https://docs.sandstorm.org/en/latest/using/security-practices/) in the Sandstorm documentation.

## How to Package Apps

See [the developer hub in the Sandstorm documentation](https://docs.sandstorm.org/en/latest/developing/).

### System apps

To package an app that creates only server-owned grains, set `isSystemApp = true`
inside `manifest` in `sandstorm-pkgdef.capnp`. The setting applies to every
creation action. Omitting it keeps the app personal. See the
[example package definitions](src/sandstorm/test-app/test-app.capnp).

On servers that support system apps, an administrator installs the package
once. All current administrators can then create and manage its grains under
**Admin → System grains**. Enabling Powerbox access for a grain is a separate
choice that makes its advertised capabilities available to invited users.

Installing a new version affects newly created grains. Choose **Upgrade grains**
to move existing system grains to that version and restart running instances.
Uninstalling removes the creation actions for all administrators and leaves
existing grains intact.

## Contribute

Want to help? Check out [CONTRIBUTING.md](https://github.com/sandstorm-org/sandstorm/blob/dev/CONTRIBUTING.md). Also see our [community page](https://sandstorm.org/community) or get on our [discussion group](https://groups.io/g/sandstorm-dev-group) and let us know!
