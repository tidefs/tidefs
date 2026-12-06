(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Arith.PeanoNat Lists.List.
Require Import MountStartup.
Import ListNotations.

(* One session, one serial dispatcher. A higher major invites another INIT;
   a successfully written errno or version proposal is not an admission. *)
Inductive reply := Declined | Proposal | Accepted.
Inductive action := Wait | Announce | Stop.
Definition complete (expected:nat) (written:option nat) :=
  match written with None=>false | Some n=>Nat.eqb n expected end.
Definition finish (r:reply) (full:bool) :=
  if full then match r with Accepted=>Announce | _=>Wait end else Stop.
Theorem announcement_exact r n w : finish r (complete n w)=Announce <-> r=Accepted /\ w=Some n.
Proof. destruct w as [k|]; cbn; [destruct (Nat.eqb_spec k n)|]; subst; destruct r; cbn; intuition congruence. Qed.

Inductive phase := Pending | Ready | Failed.
Definition advance p r full := match p with Pending=>match finish r full with
  | Wait=>Pending | Announce=>Ready | Stop=>Failed end | _=>p end.
Definition first t := fold_left (fun p e=>advance p (fst e) (snd e)) t Pending.
Definition waiting e := (fst e=Declined \/ fst e=Proposal) /\ snd e=true.
Theorem first_receipt t : first t = Ready <-> exists pre post,
  t=pre ++ (Accepted,true)::post /\ Forall waiting pre.
Proof.
  assert (stable:forall l p,p<>Pending -> fold_left (fun p e=>advance p (fst e) (snd e)) l p=p).
  { induction l as [|[r b] rest IH]; intros [] H; cbn; try contradiction; try reflexivity; apply IH; discriminate. }
  induction t as [|[r b] rest IH]; unfold first in *; cbn.
  - split; [discriminate|intros [[|a pre] [post [H _]]]; discriminate].
  - split.
    + destruct r,b; cbn; try rewrite stable by discriminate; try discriminate.
      * intros H; apply IH in H as [pre [post [-> P]]]. exists ((Declined,true)::pre),post; split; [reflexivity|constructor;[unfold waiting; cbn; auto|assumption]].
      * intros H; apply IH in H as [pre [post [-> P]]]. exists ((Proposal,true)::pre),post; split; [reflexivity|constructor;[unfold waiting; cbn; auto|assumption]].
      * intros _; exists [],rest; split; [reflexivity|constructor].
    + intros [[|a pre] [post [H P]]]; inversion H; subst.
      * now apply stable.
      * inversion P as [|e es [[D|D] B] Ps]; subst; cbn in D,B; subst; cbn; apply IH; exists pre,post; auto.
Qed.
Theorem mount_success_after_reply t clean : outcome (match first t with Ready=>true | _=>false end) clean=Served ->
  exists pre post,t=pre ++ (Accepted,true)::post /\ Forall waiting pre.
Proof. rewrite success_exact; intros [E _]; apply first_receipt; destruct (first t); congruence. Qed.
