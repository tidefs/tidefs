(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Arith.PeanoNat Lia.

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
