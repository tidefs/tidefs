(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.

(* 050's journaled, non-quota case. Mount presentation and the ability
   to publish replay to the backing media are independent. *)
Inductive mount_result := Refused | CleanView | UnreplayedView | ReplayedView.
Definition mount_result_for (media_writable dirty skip_replay : bool) :=
  if dirty then
    if skip_replay then UnreplayedView else
    if media_writable then ReplayedView else Refused
  else CleanView.
Definition presents_readonly media_writable request_ro skip_replay :=
  negb media_writable || request_ro || skip_replay.

Theorem protected_dirty_needs_explicit_skip skip :
  mount_result_for false true skip = Refused <-> skip = false.
Proof. now destruct skip. Qed.

Theorem skip_is_readonly_and_does_not_publish writable requested :
  mount_result_for writable true true = UnreplayedView /\
  presents_readonly writable requested true = true.
Proof. destruct writable, requested; easy. Qed.

Theorem readonly_presentation_allows_replay_on_writable_media :
  mount_result_for true true false = ReplayedView /\
  presents_readonly true true false = true.
Proof. easy. Qed.

(* 052/054: two decimal digits encode a name. The exact manifest is
   sorted and every entry is a regular empty file. This is the namespace
   assertion, not a model of log sectors, tuning, or XFS logprint output. *)
Definition hundred_names := seq 0 100.
Definition word_eqb (x y : list nat) :=
  if list_eq_dec Nat.eq_dec x y then true else false.
Theorem word_eqb_exact x y : word_eqb x y = true <-> x = y.
Proof. unfold word_eqb. now destruct (list_eq_dec Nat.eq_dec x y). Qed.

Definition accept_hundred regular_empty names := regular_empty && word_eqb names hundred_names.
Theorem names_052_054_exact regular_empty names :
  accept_hundred regular_empty names = true <-> regular_empty = true /\ names = hundred_names.
Proof. unfold accept_hundred. now rewrite andb_true_iff, word_eqb_exact. Qed.
Theorem name_count : length hundred_names = 100.
Proof. apply length_seq. Qed.
Theorem name_members k : In k hundred_names <-> k < 100.
Proof. unfold hundred_names. rewrite in_seq. lia. Qed.

(* 053: tags 1 (owner), 2 (named user), 4 (owning group), 8 (named
   group), 16 (mask), 32 (other). Each triple is tag, qualifier, rwx bits.
   Qualifier 0 on unqualified entries is a normalized sentinel. *)
Definition access_acls id : list (list nat) :=
  [ [1;0;4; 4;0;7; 32;0;6];
    [1;0;5; 4;0;0; 32;0;0];
    [1;0;0; 4;0;5; 32;0;0];
    [1;0;0; 4;0;0; 32;0;5];
    [1;0;0; 4;0;5; 32;0;7];
    [1;0;0; 2;id;5; 4;0;0; 16;0;7; 32;0;0];
    [1;0;7; 4;0;5; 32;0;4];
    [1;0;0; 4;0;0; 8;id;5; 16;0;2; 32;0;0] ].
Definition records_eqb (x y : list (list nat)) :=
  if list_eq_dec (list_eq_dec Nat.eq_dec) x y then true else false.
Theorem records_eqb_exact x y : records_eqb x y = true <-> x = y.
Proof. unfold records_eqb. now destruct (list_eq_dec _ x y). Qed.

Definition accept_acls id before after :=
  records_eqb before (access_acls id) && records_eqb after before.
Theorem acls_053_exact id before after :
  accept_acls id before after = true <-> before = access_acls id /\ after = before.
Proof. unfold accept_acls. now rewrite andb_true_iff, !records_eqb_exact. Qed.

Corollary acls_053_cannot_accept_two_matching_wrong_images id wrong :
  wrong <> access_acls id -> accept_acls id wrong wrong = false.
Proof. intros Bad. destruct (accept_acls id wrong wrong) eqn:E; [|easy].
  apply acls_053_exact in E; tauto. Qed.

(* 055 compares complete recursive listings; the companion includes
   full parent paths and types. 051 also requires cleanup after recovery.
   Canonical input order, successful enumeration and barrier delivery are
   observation obligations, not conclusions about the implementation. *)
Definition accept_listing observed_complete before after :=
  observed_complete && records_eqb before after.
Theorem listing_055_exact observed_complete before after :
  accept_listing observed_complete before after = true <->
  observed_complete = true /\ after = before.
Proof. unfold accept_listing. rewrite andb_true_iff, records_eqb_exact.
  split; intros [? E]; split; auto. Qed.

Definition accept_empty_cleanup enumerated remaining :=
  enumerated && records_eqb remaining [].
Theorem cleanup_051_exact enumerated remaining :
  accept_empty_cleanup enumerated remaining = true <->
  enumerated = true /\ remaining = [].
Proof. unfold accept_empty_cleanup. now rewrite andb_true_iff, records_eqb_exact. Qed.

(* 077's two copy passes use a directory with a named-user default ACL.
   The access ACL limits owner, mask and other to the requested mode;
   the named entry and owning-group entry are themselves not rewritten.
   A directory also inherits the unmodified default ACL. *)
Definition copy_acl qualifier owner mask other : list nat :=
  [1;0;owner; 2;qualifier;7; 4;0;7; 16;0;mask; 32;0;other].
Definition inherited_copy_acl qualifier owner group other :=
  copy_acl qualifier (Nat.land owner 7) (Nat.land group 7) (Nat.land other 5).
Definition copy_default_acl qualifier is_dir :=
  if is_dir : bool then copy_acl qualifier 7 7 5 else [].

Example inherited_copy_file qualifier :
  inherited_copy_acl qualifier 6 6 2 = copy_acl qualifier 6 6 0 /\
  copy_default_acl qualifier false = [].
Proof. simpl; auto. Qed.

Example inherited_copy_directory qualifier :
  inherited_copy_acl qualifier 7 7 1 = copy_acl qualifier 7 7 1 /\
  copy_default_acl qualifier true = copy_acl qualifier 7 7 5.
Proof. simpl; auto. Qed.

(* Zero truncate changes EOF, not the identity/mode, user xattr or ACL.
   These rows are metadata images (including complete normalized xattr
   bytes), not a claim about reclaim timing or privilege stripping. *)
Definition zero_truncate_accepts (eof : nat) before live recovered :=
  (eof =? 0) && records_eqb before live && records_eqb before recovered.

Theorem zero_truncate_preserves_metadata eof before live recovered :
  zero_truncate_accepts eof before live recovered = true <->
  eof = 0 /\ live = before /\ recovered = before.
Proof. unfold zero_truncate_accepts. rewrite !andb_true_iff, Nat.eqb_eq, !records_eqb_exact; intuition. Qed.
