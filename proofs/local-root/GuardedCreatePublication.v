(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Exact means durable bytes verified for this identity and layout, not a
   successful write. Other includes a torn, foreign, or unreadable value.
   Held custody, qualified media and an exact intended roster are inputs. *)
Inductive observation := Blank | Exact | Other.

Definition matches (want seen : observation) : bool :=
  match want, seen with
  | Blank, Blank | Exact, Exact | Other, Other => true
  | _, _ => false
  end.

Inductive admission := Fence | StartBlank | CompleteLabel | Complete.

Definition prerequisites raw guard genesis roots :=
  matches Exact raw && matches Exact guard && matches Exact genesis &&
  matches Exact roots.

Definition admit qualified held raw guard genesis roots backup leading :=
  if qualified && held then
    match raw, guard, genesis, roots, backup, leading with
    | Blank, Blank, Blank, Blank, Blank, Blank => StartBlank
    | Exact, Exact, Exact, Exact, Exact, Blank => CompleteLabel
    | Exact, Exact, Exact, Exact, Exact, Exact => Complete
    | _, _, _, _, _, _ => Fence
    end
  else Fence.

(* A live creator advances only after the previous bytes have crossed a
   barrier and exact readback. A cut affects the pending write only; the
   next open reclassifies actual media, not this in-memory phase. *)
Inductive phase := Raw | Guard | Genesis | Roots | Backup | Leading.

Definition after_cut qualified held (pending : phase) (seen : observation) :=
  match pending with
  | Raw => admit qualified held seen Blank Blank Blank Blank Blank
  | Guard => admit qualified held Exact seen Blank Blank Blank Blank
  | Genesis => admit qualified held Exact Exact seen Blank Blank Blank
  | Roots => admit qualified held Exact Exact Exact seen Blank Blank
  | Backup => admit qualified held Exact Exact Exact Exact seen Blank
  | Leading => admit qualified held Exact Exact Exact Exact Exact seen
  end.

Theorem label_completion_requires_verified_prerequisites
    qualified held raw guard genesis roots backup leading :
  admit qualified held raw guard genesis roots backup leading = CompleteLabel ->
  qualified = true /\ held = true /\
  prerequisites raw guard genesis roots = true /\ backup = Exact /\ leading = Blank.
Proof.
  destruct qualified, held, raw, guard, genesis, roots, backup, leading;
    simpl; intuition discriminate.
Qed.

Theorem a_cut_cannot_restart_a_nonblank_attempt pending seen :
  after_cut true true pending seen = StartBlank -> pending = Raw /\ seen = Blank.
Proof. destruct pending, seen; simpl; intuition discriminate. Qed.

Theorem any_torn_write_fences pending : after_cut true true pending Other = Fence.
Proof. destruct pending; reflexivity. Qed.

Theorem leading_alone_does_not_authorize_creation raw guard genesis roots :
  admit true true raw guard genesis roots Blank Exact = Fence.
Proof. destruct raw, guard, genesis, roots; reflexivity. Qed.

Theorem exact_backup_can_fill_only_the_missing_leading_label :
  after_cut true true Backup Exact = CompleteLabel /\
  after_cut true true Leading Blank = CompleteLabel /\
  after_cut true true Leading Exact = Complete.
Proof. repeat split; reflexivity. Qed.

Theorem without_carrier_qualification_or_custody_no_cut_admits pending seen :
  after_cut false true pending seen = Fence /\ after_cut true false pending seen = Fence.
Proof. destruct pending; split; reflexivity. Qed.

Print Assumptions label_completion_requires_verified_prerequisites.
Print Assumptions a_cut_cannot_restart_a_nonblank_attempt.
Print Assumptions any_torn_write_fences.
Print Assumptions leading_alone_does_not_authorize_creation.
Print Assumptions exact_backup_can_fill_only_the_missing_leading_label.
Print Assumptions without_carrier_qualification_or_custody_no_cut_admits.

(* Reported Linux geometry is a necessary observation, not a physical
   qualification. Qualification includes independent evidence of adjacent
   region isolation and persistence. *)
Definition may_begin probe_fits qualified held := probe_fits && qualified && held.

Theorem reported_geometry_alone_never_authorizes_creation held :
  may_begin true false held = false.
Proof. destruct held; reflexivity. Qed.

Theorem missing_or_incompatible_geometry_fences qualified held :
  may_begin false qualified held = false.
Proof. reflexivity. Qed.

Print Assumptions reported_geometry_alone_never_authorizes_creation.
Print Assumptions missing_or_incompatible_geometry_fences.

(* A recognizable orphan guard is contradictory evidence, even when the
   raw header is blank and the guard cannot be authenticated in isolation. *)
Theorem orphan_guard_is_not_blank genesis roots backup leading :
  admit true true Blank Other genesis roots backup leading = Fence.
Proof. destruct genesis, roots, backup, leading; reflexivity. Qed.

Print Assumptions orphan_guard_is_not_blank.

(* Old writers do not know the guarded label feature or the raw format.
   A selected legacy label cannot grant authority across a guarded header,
   and a guarded label is sufficient to stop an otherwise legacy open. *)
Definition legacy_can_open label_allows raw_allows := label_allows && raw_allows.

Theorem either_guarded_format_identity_fences_legacy label_allows raw_allows :
  legacy_can_open false raw_allows = false /\ legacy_can_open label_allows false = false.
Proof. destruct label_allows; split; reflexivity. Qed.

Print Assumptions either_guarded_format_identity_fences_legacy.

(* Exact byte observations used for the raw and genesis prerequisites.
   This is evidence, not the independent roots, labels or write custody. *)
Definition initial_store_verified identity clear_one span receipt marker stop no_destroy :=
  identity && clear_one && span && receipt && marker && stop && no_destroy.

Theorem initial_store_requires_every_exact_observation
    identity clear_one span receipt marker stop no_destroy :
  initial_store_verified identity clear_one span receipt marker stop no_destroy = true ->
  identity = true /\ clear_one = true /\ span = true /\ receipt = true /\
  marker = true /\ stop = true /\ no_destroy = true.
Proof.
  destruct identity, clear_one, span, receipt, marker, stop, no_destroy;
    simpl; intuition discriminate.
Qed.

Print Assumptions initial_store_requires_every_exact_observation.

(* A retained inspection reports a publication cut, never a write permit. *)
Inductive publication_evidence := Refused | TrailingOnly | BothExact.

Definition observe_publication store roots trailing leading :=
  if store && roots then
    match trailing, leading with
    | Exact, Blank => TrailingOnly
    | Exact, Exact => BothExact
    | _, _ => Refused
    end
  else Refused.

Theorem trailing_only_requires_exact_initial_prerequisites store roots trailing leading :
  observe_publication store roots trailing leading = TrailingOnly ->
  store = true /\ roots = true /\ trailing = Exact /\ leading = Blank.
Proof. destruct store, roots, trailing, leading; simpl; intuition discriminate. Qed.

Theorem both_labels_require_exact_initial_prerequisites store roots trailing leading :
  observe_publication store roots trailing leading = BothExact ->
  store = true /\ roots = true /\ trailing = Exact /\ leading = Exact.
Proof. destruct store, roots, trailing, leading; simpl; intuition discriminate. Qed.

Print Assumptions trailing_only_requires_exact_initial_prerequisites.
Print Assumptions both_labels_require_exact_initial_prerequisites.
