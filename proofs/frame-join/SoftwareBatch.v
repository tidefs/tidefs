(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool Strings.String Strings.Ascii.
Import ListNotations.

(* A successful write-all phase covers exactly the reserved, disjoint
   slots. A successful file-wide barrier makes all of those writes durable.
   CheckAll authenticates the exact bytes at every reserved slot. These
   effects, not their implementation by the filesystem, are the premises. *)
Inductive phase := RequireWriter | Fence | WriteAll | Barrier | CheckAll | Release.
Definition program := [RequireWriter; Fence; WriteAll; Barrier; CheckAll; Release].
Record outcomes := io { owns : bool; writes : bool; syncs : bool; exact : list bool }.
Definition passed o p := match p with
  | RequireWriter => owns o | WriteAll => writes o | Barrier => syncs o
  | CheckAll => forallb id (exact o) | _ => true end.
Definition confirmed o := forallb (passed o) program.
Theorem confirmation o : confirmed o = true ->
  owns o = true /\ writes o = true /\ syncs o = true /\ Forall (fun x => x = true) (exact o).
Proof.
  unfold confirmed, program; simpl. rewrite !andb_true_iff.
  intros [Ho [Hw [Hs [He _]]]]; repeat split; auto.
  apply Forall_forall; intros x Hx. apply forallb_forall with (x:=x) in He; auto.
Qed.

(* Before the checked batch and Join completions have finished, no new
   descriptor can reference staged slots. The prior graph and its slots
   remain intact by the allocation grant; the descriptor protocol separately
   decides which generation is recoverable after a descriptor write. *)
Definition root_ready o drained := confirmed o && drained.
Theorem no_root_without_exact_receipts o drained : root_ready o drained = true ->
  syncs o = true /\ drained = true /\ Forall (fun x => x = true) (exact o).
Proof. unfold root_ready; rewrite andb_true_iff. intros [H D].
  apply confirmation in H; intuition.
Qed.

Local Open Scope string_scope.
Definition nl := String (ascii_of_nat 10) "".
Definition render p := match p with
  | RequireWriter => "    self.writer.require_writer()?;"
  | Fence => "    self.writer.fenced = true;"
  | WriteAll => concat nl ["    let file = &self.writer.member.file;";
       "    for slot in &self.slots {";
       "        file.write_all_at(&*slot.image, slot.submitted.placement.offset)?;";
       "    }"]
  | Barrier => "    sync(file)?;"
  | CheckAll => concat nl ["    let mut confirmed = Vec::with_capacity(self.slots.len());";
       "    let mut seen = [0; FRAME_BYTES];";
       "    for slot in &self.slots {";
       "        let binding = slot.submitted;";
       "        file.read_exact_at(&mut seen, binding.placement.offset)?;";
       "        verify(&binding.placement.frame, &seen)?;";
       "        if seen != *slot.image { return Err(Error::ReadbackMismatch); }";
       "        confirmed.push((binding, LocalReceipt(binding)));";
       "    }"]
  | Release => "    self.writer.fenced = false;" end.
Set Printing Width 10000.
Redirect "software-batch" Eval vm_compute in (concat nl (["{"] ++ map render program ++ ["    Ok(confirmed)"; "}"])).
