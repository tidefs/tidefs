(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Strings.String.
Require Import SlotReuse.
Import ListNotations.
(* A frame identity includes its canonical key, digest and length. The pack
   driver supplies durable only after fs-verity, inode + name barriers and a
   full readback. This model does not prove the host filesystem's barriers. *)
Inductive requirement := Current | LocalRow | Durable | Room.
Definition checks := [Current;LocalRow;Durable;Room].
Definition allowed cut local durable room := forallb (fun c=>match c with
 | Current=>cut | LocalRow=>local | Durable=>durable | Room=>room end) checks.
Lemma publication_exact c l d r : allowed c l d r=true <-> c=true /\ l=true /\ d=true /\ r=true.
Proof. unfold allowed,checks;simpl;rewrite andb_true_r,!andb_true_iff;tauto. Qed.
Inductive location := Member (slot:nat) | External.
Definition row := (nat*location)%type.
Definition publish (r:row) cut durable room := if allowed cut
 (match snd r with Member _=>true|External=>false end) durable room
 then Some (fst r,External) else None.
Theorem publish_exact k s c d m out : publish (k,Member s) c d m=Some out ->
 c=true /\ d=true /\ m=true /\ out=(k,External).
Proof. unfold publish;simpl snd;simpl fst;destruct (allowed c true d m) eqn:E;try discriminate.
 apply publication_exact in E;intro H;inversion H;tauto. Qed.
Definition read (member:nat->option nat) (pack:option nat) (r:row) :=
 let expected:=fst r in match (match snd r with Member s=>member s|External=>pack end) with
 | Some k=>if Nat.eqb k expected then Some k else None | None=>None end.
Theorem cold_after_reuse k member other : read member (Some k) (k,External)=Some k /\
 read member None (k,External)=None /\ (other<>k->read member (Some other) (k,External)=None).
Proof. unfold read;simpl;rewrite Nat.eqb_refl;repeat split;intro N;apply Nat.eqb_neq in N;now rewrite N. Qed.
Definition uses s (r:row) := match snd r with Member p=>Nat.eqb s p|External=>false end.
Definition marked retained pins p s := match p with SlotReuse.Retained=>existsb (uses s) retained
 | SlotReuse.Detached=>existsb (Nat.eqb s) pins end.
Theorem predecessor_or_snapshot_protects retained pins k s start count budget :
 In (k,Member s) retained -> ~In s (batch (marked retained pins) start count budget).
Proof. intros H G;apply granted_slot in G as [_ N];specialize (N Retained);unfold marked in N.
 assert (E:existsb (uses s) retained=true) by (apply existsb_exists;exists (k,Member s);split;[exact H|simpl;apply Nat.eqb_refl]). congruence. Qed.
Local Open Scope string_scope.
Definition name c:=match c with Current=>"same_cut"|LocalRow=>"member_row"|Durable=>"durable"|Room=>"metadata_room" end.
Set Printing Width 1000000.
Redirect "authority_publish" Eval vm_compute in (concat " && " (map name checks)).
