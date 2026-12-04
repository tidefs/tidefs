## ADDED Requirements

### Requirement: Reconciled scope with owner approval
The design process SHALL trace each proposed requirement to its source, recommend how to resolve conflicts and distinguish explicit instructions from inferred requirements. Only the project owner SHALL approve the requirements baseline.

#### Scenario: An old test prescribes a stronger guarantee
- **WHEN** a legacy test expects a renamed pathname to survive after a file sync
- **THEN** the audit identifies the crash model and namespace persistence question without promoting the assertion to a product promise

#### Scenario: A draft passes structural validation
- **WHEN** the OpenSpec proposal validates but the owner has not approved its requirements
- **THEN** the requirements remain proposed, not accepted or ready for implementation

### Requirement: Model client-visible filesystem and volume histories
The design SHALL make Linux FUSE and native VFS/kmod filesystem semantics the first milestone. It SHALL also specify virtiofs and vhost-user-blk as userspace backend interfaces. It SHALL distinguish application or guest observations from adapter callbacks, transport completions and stable-storage events.

#### Scenario: A cached lookup produces no filesystem callback
- **WHEN** a Linux application observes a lookup result without a corresponding request reaching TideFS
- **THEN** the model accounts for the observation and the authority of the cached entry for that carrier

#### Scenario: Guest interfaces operate on different object types
- **WHEN** a userspace backend exports a filesystem and a block volume
- **THEN** virtiofs maps guest file operations to filesystem semantics and vhost-user-blk maps block requests to volume semantics, with reset, negotiation and durability rules for each

### Requirement: Design both software and FPGA against one meaning
The design SHALL describe portable service and participant semantics, a software realization and an FPGA realization, linking each to the service, with explicit trust, proof, validation and quantitative obligations.

#### Scenario: Implementations use different internal steps
- **WHEN** software and FPGA process the same logical operation using different queues, schedules or representations
- **THEN** both designs identify the allowed externally visible effects, the resource limits and the conditions required for progress; shared terminology alone does not establish equivalence
