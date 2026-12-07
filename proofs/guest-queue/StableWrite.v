(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith.NArith Strings.String Lists.List.
From TideGuest Require ReadOnlyBlock Completion.
From TideRoot Require RootPublication.
Module R := ReadOnlyBlock.
Module C := Completion.
Module P := RootPublication.
Import ListNotations.

(* Guest OUT uses the same range proof as IN, but only device-readable data
   descriptors are admissible. Owner mode comes from the operator, not from
   features set by the frontend. *)
Definition transposed q := R.Q 0 (R.sector q) (R.output q) (R.input q) (R.capacity q) false.
Definition classify owner q := if andb owner (N.eqb (R.opcode q) 1)
  then R.eval (transposed q) R.policy else R.IoError.
Theorem write_exact owner q : classify owner q = R.ReadData <->
 owner=true /\ R.opcode q=1%N /\ R.output q=0%N /\ (0<R.input q<=131072)%N /\
 (R.input q mod 512=0)%N /\ (R.sector q*512+R.input q<=R.capacity q)%N.
Proof. unfold classify. destruct owner; cbn [andb].
 - destruct (N.eqb_spec (R.opcode q) 1) as [E|E].
   + rewrite R.read_exact. unfold R.readable,transposed; cbn; tauto.
   + split; [discriminate|tauto].
 - split;[discriminate|intros [H _];discriminate]. Qed.

(* Returning an error from a barrier does not identify a crash cut. Only the
   acknowledged storage publication may produce a success status. Queue or
   notification loss can hide either status, but never changes disk history. *)
Inductive status := OK | IOERR.
Definition prepare t := match t with P.Acknowledged=>OK | _=>IOERR end.
Definition visible t (delivered:bool) := if delivered then Some (prepare t) else None.
Theorem observed_success_bound d floor cut delivered n : P.reachable d floor ->
 (P.highest d=0 \/ P.mirrored d (P.highest d)) ->
 visible cut delivered=Some OK -> P.select (P.publish d (S (P.highest d)) cut)=Some n ->
 S (P.highest d)<=n.
Proof. intros H Ready V Selected. destruct delivered,cut; try discriminate.
 eapply P.no_acknowledged_rollback;[exact (P.Rotate d floor P.Acknowledged H Ready)|exact Selected]. Qed.
Example lost_reply_can_hide_commit : visible P.Acknowledged false=None /\
 P.select (P.publish P.empty 1 P.Acknowledged)=Some 1.
Proof. split; reflexivity. Qed.
Example error_can_hide_commit : visible (P.AtBackup P.Whole) true=Some IOERR /\
 P.select (P.publish P.empty 1 (P.AtBackup P.Whole))=Some 1.
Proof. split; reflexivity. Qed.
Theorem lost_ring_cut_never_reenters answer retired st :
 (snd (C.execute answer C.schedule)=C.Fault \/ retired=false) ->
 C.binding C.WritingPin (C.EndWrite (snd (C.execute answer C.schedule)) retired) st ->
 st=C.TerminalPin /\ forall c n, ~C.binding st c n.
Proof. apply C.failed_cut_is_terminal. Qed.

(* Operator selected writer handle; the two trusted primitives are the
   verified read planner and the stable result of AttachedVolume::write. *)
Local Open Scope string_scope.
Definition rust_status s := match s with OK=>"Reply::Ok(Vec::new())" | IOERR=>"Reply::IoError" end.
Definition stable_reply := "match result { Ok(_) => " ++ rust_status (prepare P.Acknowledged) ++
 ", Err(_) => " ++ rust_status (prepare (P.AtBackup P.Unchanged)) ++ " }".
Inductive arg := InputBytes | OutputBytes.
Definition args := (OutputBytes,InputBytes).
Definition value q a := match a with InputBytes=>R.input q|OutputBytes=>R.output q end.
Lemma translated q : transposed q=R.Q 0 (R.sector q) (value q (fst args)) (value q (snd args)) (R.capacity q) false.
Proof. reflexivity. Qed.
Definition rust_arg a := match a with InputBytes=>"r.input.len() as u64"|OutputBytes=>"r.output_len as u64" end.
Definition address_check := "plan(0, r.sector, " ++ rust_arg (fst args) ++ ", " ++ rust_arg (snd args) ++ ", capacity, false)".
