# Security policy

Please report vulnerabilities privately through GitHub's **Report a vulnerability** button
(Security tab of this repository), not in public issues. Include steps to reproduce and the
Tern version. We aim to reply within a week.

Tern runs web content in sandboxed processes; sandbox escapes, certificate-validation bugs,
same-origin or CSP bypasses and extension privilege issues are the most important reports.
Engine bugs that also affect Servo should be reported upstream as well, after a fix is ready.
