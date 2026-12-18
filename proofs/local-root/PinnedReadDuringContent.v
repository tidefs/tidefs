(* Separate read completion from the Pool's exclusive mutation authority. *)
From Stdlib Require Import Arith Bool.

Inductive Status := Waiting | CheckedBytes | ClosedPeer | Unknown.
Inductive Reply := NoReply | ExactBytes | ReadError.
Definition may_lend head wanted bound clean pending_follower :=
  negb (Nat.eqb head wanted) && bound && clean && negb pending_follower.
Definition completion s := match s with
  | Waiting => NoReply | CheckedBytes => ExactBytes
  | ClosedPeer | Unknown => ReadError end.
Definition fenced s := match s with Unknown => true | _ => false end.
Definition live_lent_io s := match s with Waiting | Unknown => true | _ => false end.
Definition pin_after_collect s := match s with Waiting => true | _ => false end.
Definition reuse_allowed s := negb (fenced s || pin_after_collect s).

Theorem no_read_bypass_for_the_edit_or_older_ordinary_request :
  forall head wanted bound clean follower,
    may_lend head wanted bound clean follower = true ->
    wanted <> head /\ bound = true /\ clean = true /\ follower = false.
Proof.
  intros head wanted bound clean follower H.
  unfold may_lend in H.
  repeat rewrite andb_true_iff in H.
  destruct H as [[[He Hb] Hc] Hf].
  apply negb_true_iff, Nat.eqb_neq in He.
  apply negb_true_iff in Hf. auto.
Qed.

Theorem only_checked_bytes_can_reply : forall s,
  completion s = ExactBytes -> s = CheckedBytes.
Proof. destruct s; cbv; intro H; try discriminate; reflexivity. Qed.

Theorem uncertain_media_read_never_allows_reuse : forall s,
  live_lent_io s = true -> reuse_allowed s = false.
Proof. destruct s; cbv; intro H; try discriminate; reflexivity. Qed.

(* The mount owns the lending handle. A successful descriptor handoff also
   gives the worker independent custody of that same import record. *)
Definition import_record_busy lending delegated := lending || delegated.
Definition may_export joined lending delegated :=
  joined && negb (import_record_busy lending delegated).

Theorem joining_and_retiring_do_not_authorize_export_with_a_live_worker :
  forall lending, may_export true lending true = false.
Proof. destruct lending; reflexivity. Qed.

Theorem retaining_the_idle_lender_blocks_clean_export :
  may_export true true false = false.
Proof. reflexivity. Qed.

Theorem a_joined_idle_mount_can_export_after_retiring_the_lender :
  may_export true false false = true.
Proof. reflexivity. Qed.

(* The first ordinary carrier keeps the receiver in strict order on both
   sides of a parked read. No read can bypass an older deferred frame. *)
Definition may_lend_ordinary occupied older_deferred bound clean :=
  negb occupied && negb older_deferred && bound && clean.
Definition may_apply_later_mutation s :=
  negb (match completion s with NoReply => true | _ => false end) && reuse_allowed s.

Theorem no_ordinary_lend_without_an_exact_clean_binding_and_receiver_turn :
  forall occupied older_deferred bound clean,
    may_lend_ordinary occupied older_deferred bound clean = true ->
    occupied = false /\ older_deferred = false /\ bound = true /\ clean = true.
Proof.
  intros occupied older_deferred bound clean H.
  unfold may_lend_ordinary in H.
  repeat rewrite andb_true_iff in H.
  destruct H as [[[Ho Hd] Hb] Hc].
  apply negb_true_iff in Ho, Hd. auto.
Qed.

Theorem no_later_mutation_before_retirement_or_after_an_unknown_retirement :
  forall s, live_lent_io s = true -> may_apply_later_mutation s = false.
Proof. destruct s; cbv; intro H; try discriminate; reflexivity. Qed.

Theorem exact_reply_or_worker_eof_allows_later_mutation :
  may_apply_later_mutation CheckedBytes = true /\ may_apply_later_mutation ClosedPeer = true.
Proof. split; reflexivity. Qed.
