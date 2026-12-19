(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The imported owner owns the counter series. Carrier attach and detach
   may update its count, not the import ID. A new import chooses a fresh
   ID. Freshness of a generated ID is an assumption, not a random proof. *)
Record sample := Sample {
  pool : nat;
  import_id : option nat;
  hits : option nat;
}.

Definition deltas (older newer : sample) : option nat :=
  match import_id older, import_id newer, hits older, hits newer with
  | Some a, Some b, Some x, Some y =>
      if (pool older =? pool newer) && (a =? b) && (x <=? y)
      then Some (y - x) else None
  | _, _, _, _ => None
  end.

Theorem mount_changes_keep_the_series p i x y :
  x <= y -> deltas (Sample p (Some i) (Some x)) (Sample p (Some i) (Some y)) = Some (y - x).
Proof. intros Le. unfold deltas; cbn [import_id pool hits].
  now rewrite !Nat.eqb_refl, (proj2 (Nat.leb_le x y) Le). Qed.

Theorem different_import_does_not_join p old new x y :
  old <> new -> deltas (Sample p (Some old) (Some x)) (Sample p (Some new) (Some y)) = None.
Proof. intros Fresh. unfold deltas; cbn [import_id pool hits].
  now rewrite Nat.eqb_refl, (proj2 (Nat.eqb_neq old new) Fresh). Qed.

Theorem different_pool_does_not_join p q i x y :
  p <> q -> deltas (Sample p (Some i) (Some x)) (Sample q (Some i) (Some y)) = None.
Proof. intros Other. unfold deltas; cbn [import_id pool hits].
  now rewrite (proj2 (Nat.eqb_neq p q) Other). Qed.

Theorem no_identity_or_activity_means_no_delta p i x y :
  deltas (Sample p None (Some x)) (Sample p (Some i) (Some y)) = None /\
  deltas (Sample p (Some i) (Some x)) (Sample p (Some i) None) = None.
Proof. split; reflexivity. Qed.

Print Assumptions mount_changes_keep_the_series.
Print Assumptions different_import_does_not_join.
Print Assumptions different_pool_does_not_join.
Print Assumptions no_identity_or_activity_means_no_delta.

(* Busy means a typed retryable refusal for this exact status operation.
   A transport failure or any other error is terminal, not a sample. *)
Inductive watch_reply := Busy | Failure | Report (s : sample).
Inductive watch_step_result := Skip (pinned : option nat) | Emit (id : nat) | Stop.

Definition watch_step expected pinned reply :=
  match reply with
  | Busy => Skip pinned
  | Failure => Stop
  | Report s =>
      match import_id s with
      | None => Stop
      | Some id =>
          if (pool s =? expected) &&
             (match pinned with Some first => first =? id | None => true end)
          then Emit id else Stop
      end
  end.

Theorem busy_poll_skips_without_changing_import expected pinned :
  watch_step expected pinned Busy = Skip pinned.
Proof. reflexivity. Qed.

Theorem report_after_busy_confirms_the_pinned_import expected first s id :
  watch_step expected (Some first) (Report s) = Emit id ->
  pool s = expected /\ import_id s = Some first /\ id = first.
Proof.
  unfold watch_step. destruct (import_id s) as [candidate|] eqn:Import;
    [|discriminate].
  destruct ((pool s =? expected) && (first =? candidate)) eqn:Matches;
    [|discriminate].
  apply andb_true_iff in Matches as [Pool Id].
  apply Nat.eqb_eq in Pool. apply Nat.eqb_eq in Id.
  intros E. inversion E. subst. auto.
Qed.

Print Assumptions busy_poll_skips_without_changing_import.
Print Assumptions report_after_busy_confirms_the_pinned_import.

(* The runtime manifest publishes the same optional tag as status. It
   locates a counter series but does not replace live Pool validation. *)
Definition published_cache_scope (s : sample) := (pool s, import_id s).

Theorem discovered_scope_rejects_successor_before_first_sample first successor id later :
  import_id first = Some id -> import_id successor = Some later -> id <> later ->
  let (expected, pin) := published_cache_scope first in
  watch_step expected pin (Report successor) = Stop.
Proof.
  intros Initial Successor Fresh. simpl. rewrite Initial.
  unfold watch_step. rewrite Successor, (proj2 (Nat.eqb_neq id later) Fresh), andb_false_r.
  reflexivity.
Qed.

Theorem manifest_without_tag_does_not_invent_a_pin p activity :
  published_cache_scope (Sample p None activity) = (p, None).
Proof. reflexivity. Qed.

Print Assumptions discovered_scope_rejects_successor_before_first_sample.
Print Assumptions manifest_without_tag_does_not_invent_a_pin.
