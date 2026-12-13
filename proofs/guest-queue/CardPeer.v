(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Arith.PeanoNat Lia.
From TideMount Require MountLabelActivation.

(* One stop-and-wait lane in one installed session. A tag names the
   authenticated request, including domain, direction and ordinal. The
   peer checks the full binding before consulting the cache. [fresh]
   includes the ordinal, generation and predecessor checks. *)
Record Frame := frame {
  admitted : bool;
  tag : nat;
  op : nat;
  fresh : bool
}.
Inductive Lane := Live (last : nat) (cached : option (nat * nat)) | Fenced.
Inductive Result := Ignore | Repeat (bytes : nat) | Advance | Dispatch | Fail.
Definition step (l : Lane) (f : Frame) (dispatch ok : bool) (reply : nat) :=
  match l with
  | Fenced => (Fenced, Ignore)
  | Live last cached =>
    if admitted f then
      let retry := match cached with
                   | Some (t, _) => Nat.eqb (tag f) t
                   | None => false
                   end in
      if retry then (l, Repeat (snd (match cached with Some c => c | None => (0,0) end)))
      else if fresh f && (last <=? op f) && ok then
        (Live (op f) (Some (tag f, reply)), if dispatch then Dispatch else Advance)
      else (Fenced, Fail)
    else (l, Ignore)
  end.

Theorem no_foreign_effect l f d ok r : admitted f = false ->
  step l f d ok r = (l, Ignore).
Proof. destruct l; simpl; intros E; try rewrite E; reflexivity. Qed.

Theorem identical_retry last f answer dispatch ok other : admitted f = true ->
  let lane := Live last (Some (tag f, answer)) in
  step lane f dispatch ok other = (lane, Repeat answer).
Proof. cbn. intros E. rewrite E, Nat.eqb_refl. reflexivity. Qed.

Theorem dispatch_installs_answer l f ok r next :
  step l f true ok r = (next, Dispatch) ->
  admitted f = true /\ fresh f = true /\ ok = true /\
  next = Live (op f) (Some (tag f, r)).
Proof.
  destruct l as [last cached|]; cbn; try discriminate.
  destruct (admitted f); [|discriminate].
  destruct (match cached with Some (t, _) => tag f =? t | None => false end);
    [discriminate|].
  destruct (fresh f && (last <=? op f) && ok) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E. intros H. inversion H; subst. tauto.
Qed.

Theorem dispatch_once l f ok r next : step l f true ok r = (next, Dispatch) ->
  forall later_ok later_reply, step next f true later_ok later_reply = (next, Repeat r).
Proof.
  intros H. apply dispatch_installs_answer in H as (A & _ & _ & ->).
  intros. apply identical_retry. exact A.
Qed.

Theorem no_old_dispatch last saved f ok r next : op f < last ->
  step (Live last saved) f true ok r <> (next, Dispatch).
Proof.
  cbn. intros E. destruct (admitted f); [|discriminate].
  destruct (match saved with Some (t, _) => tag f =? t | None => false end);
    [discriminate|].
  apply Nat.leb_gt in E. rewrite E, andb_false_r. discriminate.
Qed.

Theorem failed_dispatch_terminal l f r next : step l f true false r = (next, Fail) ->
  forall g d ok reply, step next g d ok reply = (Fenced, Ignore).
Proof.
  destruct l as [last cached|]; cbn; try discriminate.
  destruct (admitted f); [|discriminate].
  destruct (match cached with Some (t, _) => tag f =? t | None => false end);
    [discriminate|].
  rewrite andb_false_r. intros H. inversion H; subst. reflexivity.
Qed.

(* The file grant stays pinned while the mounted owner advances. A clean
   handback conveys the owner's final Pool generation, not the wire pin.
   Assume one history for the selected Pool and mounted dataset. *)
Definition file_handback (pin closed : nat) (clean exported : bool) :=
  if clean && exported && (pin <=? closed) then Some closed else None.
Definition file_grant (floor probe mounted : nat) (same_dataset : bool) :=
  if same_dataset && (floor <=? probe) && (probe <=? mounted)
  then Some mounted else None.

Theorem file_successor_floor pin closed clean exported floor probe mounted same next :
  file_handback pin closed clean exported = Some floor ->
  file_grant floor probe mounted same = Some next ->
  clean = true /\ exported = true /\ same = true /\
  pin <= closed /\ floor = closed /\ closed <= probe /\ probe <= next /\ next = mounted.
Proof.
  unfold file_handback, file_grant.
  destruct (clean && exported && (pin <=? closed)) eqn:H; [|discriminate].
  destruct (same && (floor <=? probe) && (probe <=? mounted)) eqn:G; [|discriminate].
  repeat rewrite andb_true_iff in H, G.
  repeat rewrite Nat.leb_le in H. repeat rewrite Nat.leb_le in G.
  intros [= E] [= F]. subst floor next. repeat split; intuition.
Qed.

Theorem old_file_copy_refused pin closed floor candidate mounted :
  file_handback pin closed true true = Some floor -> candidate < closed ->
  file_grant floor candidate mounted true = None.
Proof.
  unfold file_handback. cbn. destruct (pin <=? closed); [|discriminate].
  intros E L. inversion E; subst. apply Nat.leb_gt in L.
  unfold file_grant. now rewrite L.
Qed.

(* Only the private, per-child return channel can give the supervisor a
   closing generation. None includes a short record or disconnect. *)
Definition replace_owner (session opened : nat) (drained exited : bool)
    (record : option nat) :=
  match record with
  | Some closed => if drained && exited && (opened <=? closed)
                   then Some (S session, closed) else None
  | None => None
  end.

Theorem successor_requires_return session opened drained exited record next floor :
  replace_owner session opened drained exited record = Some (next, floor) ->
  drained = true /\ exited = true /\ record = Some floor /\
  opened <= floor /\ next = S session.
Proof.
  destruct record as [closed|]; [|discriminate]. unfold replace_owner.
  destruct (drained && exited && (opened <=? closed)) eqn:H; [|discriminate].
  repeat rewrite andb_true_iff in H. rewrite Nat.leb_le in H.
  intros [= E F]. subst floor next. intuition.
Qed.

(* The card names a dataset, not a FUSE opcode allowlist. The ordinary
   mount resolves the effective catalog property, including inheritance.
   [opened] includes successful policy resolution and runtime admission. *)
Module FileAccess.
Import MountLabelActivation.

Definition select_access requested catalog :=
  if requested || catalog then ReadOnly else Writable.

Theorem restricted_file_grant requested catalog exact opened :
  requested = true \/ catalog = true ->
  let access := select_access requested catalog in
  serve_carrier access exact opened <> Some ReopenWritable /\
  writes_on_export (after_probe (claim requested) access exact) = false.
Proof.
  intros H. assert (select_access requested catalog = ReadOnly) as E.
  { unfold select_access. now rewrite (proj2 (orb_true_iff _ _) H). }
  rewrite E. split.
  - apply (proj1 (no_writable_effects_for_readonly_carrier exact opened)).
  - apply resolved_readonly_cannot_touch_labels.
Qed.
End FileAccess.
