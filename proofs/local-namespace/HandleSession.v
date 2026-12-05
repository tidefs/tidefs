(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List Lia.
Import ListNotations.

(* Numeric serials may start over on import. Compare session allocation
   identities, not the serial, the member's UUID, or the payload of Arc<()>. *)
Inductive operation := Inspect | Close.
Inductive instruction := Reject | Fetch | Take.
Definition route same op := if same : bool then match op with Inspect => Fetch | Close => Take end else Reject.

Section Lifetime.
Context {Tag : Type}.
(* epoch is a mathematical issue generation, never a stored machine word. *)
Record token := Token { birth : nat; allocation : Tag; serial : nat }.
Inductive sessions : nat -> Tag -> list token -> Prop :=
| First tag : sessions 0 tag []
| Mint e tag weak n : sessions e tag weak -> sessions e tag (Token e tag n :: weak)
| DropTokens e tag weak left : sessions e tag weak -> incl left weak -> sessions e tag left
| Reimport e tag weak new : sessions e tag weak ->
    (forall h, In h weak -> allocation h <> new) -> sessions (S e) new weak.
(* Reimport can reuse an allocation identity if no remaining weak token can
   observe it. We do not assume globally unique addresses or unique serials. *)
Theorem token_identity e tag weak : sessions e tag weak -> forall h, In h weak ->
  birth h <= e /\ (allocation h = tag <-> birth h = e).
Proof.
  intro H; induction H as [tag|e tag weak n Hist IH|e tag weak left Hist IH Sub|e tag weak new Hist IH Fresh]; intros h Has.
  - inversion Has.
  - destruct Has as [<-|Has]; [cbn; intuition|apply IH; exact Has].
  - apply IH,Sub,Has.
  - specialize (IH h Has) as [B _]. specialize (Fresh h Has). split; [lia|]. split; [contradiction|lia].
Qed.

Context {Store Placement : Type}.
Variable equal_tag : forall a b : Tag, {a=b}+{a<>b}.
Variable get : Store -> nat -> option Placement.
Variable remove : Store -> nat -> option Placement * Store.
Hypothesis take_result : forall t n, fst (remove t n) = get t n.
Hypothesis take_at : forall t n, get (snd (remove t n)) n = None.
Hypothesis take_other : forall t n q, q <> n -> get (snd (remove t n)) q = get t q.
Definition run tag h op t := match route (if equal_tag (allocation h) tag then true else false) op with
  | Reject => (None,t) | Fetch => (get t (serial h),t) | Take => remove t (serial h) end.

(* None is StaleHandle. No lookup result from a later session may be observed;
   a stale CLOSE leaves every slot intact even if its serial is present. *)
Theorem stale_session_stutters e tag weak h op t : sessions e tag weak -> In h weak -> birth h <> e ->
  run tag h op t = (None,t).
Proof.
  intros H Inh Old; pose proof (token_identity _ _ _ H _ Inh) as [_ R].
  unfold run; destruct (equal_tag (allocation h) tag); [tauto|reflexivity].
Qed.
Theorem current_session_result e tag weak h op t : sessions e tag weak -> In h weak -> birth h = e ->
  fst (run tag h op t) = get t (serial h).
Proof.
  intros H Inh Now. pose proof (token_identity _ _ _ H _ Inh) as [_ R].
  unfold run; destruct (equal_tag (allocation h) tag); [destruct op; [reflexivity|apply take_result]|tauto].
Qed.
Theorem current_session_effect e tag weak h op t q : sessions e tag weak -> In h weak -> birth h = e ->
  get (snd (run tag h op t)) q = match op with Inspect => get t q
    | Close => if Nat.eq_dec q (serial h) then None else get t q end.
Proof.
  intros H Inh Now. pose proof (token_identity _ _ _ H _ Inh) as [_ R].
  unfold run; destruct (equal_tag (allocation h) tag); [|tauto]. destruct op; [reflexivity|].
  destruct (Nat.eq_dec q (serial h)) as [->|Ne]; [apply take_at|apply take_other,Ne].
Qed.
End Lifetime.
