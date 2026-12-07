(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Import ListNotations.

(* A zero-length FUA write at sector zero is a flush, not a byte write and
   not the successful empty non-FUA operation. Classify before checking for
   a data buffer; Linux need not supply one for a barrier. *)
Inductive route := OrdinaryWrite | BarrierOnly | InvalidAddress.
Definition route_write (empty fua at_zero:bool) :=
 if empty && fua then if at_zero then BarrierOnly else InvalidAddress else OrdinaryWrite.
Theorem barrier_only_exact empty fua z :
 (route_write empty fua z=BarrierOnly <-> empty=true /\ fua=true /\ z=true) /\
 (route_write empty fua z=InvalidAddress <-> empty=true /\ fua=true /\ z=false).
Proof. destruct empty,fua,z;cbn;intuition discriminate. Qed.

(* A barrier-only write does not transfer bytes. Access must permit writing
   before a flush is submitted. The submitted result is returned unchanged. *)
Definition barrier_result {E:Type} (writable empty fua zero:bool) (flushed:unit+E) :=
 match route_write empty fua zero with
 | BarrierOnly => if writable then Some flushed else None
 | _ => None end.
Theorem barrier_result_exact {E} w e f z (flushed result:unit+E) :
 barrier_result w e f z flushed=Some result <->
 w=true /\ e=true /\ f=true /\ z=true /\ result=flushed.
Proof. destruct w,e,f,z;cbn;intuition congruence. Qed.

(* Only the data route needs a slot. The backing write-barrier operation
   checks access and reports its own flush result before acknowledging. *)
Inductive step := CheckWriteAccess | Flush | CopySlot | Reject | ReplyZero | ReplyError.
Definition typed_trace empty fua zero writable success : list step :=
 match route_write empty fua zero with
 | BarrierOnly => if writable:bool then CheckWriteAccess :: Flush ::
     (if success:bool then ReplyZero else ReplyError) :: nil else CheckWriteAccess :: Reject :: nil
 | InvalidAddress => Reject :: nil
 | OrdinaryWrite => if empty then Reject :: nil else CopySlot :: nil end.
Theorem barrier_trace empty fua zero w ok : route_write empty fua zero=BarrierOnly ->
 typed_trace empty fua zero w ok = if w then CheckWriteAccess :: Flush :: (if ok then ReplyZero else ReplyError) :: nil else CheckWriteAccess :: Reject :: nil.
Proof. unfold typed_trace; now intros ->. Qed.
Theorem copy_only_for_data e f z w ok : typed_trace e f z w ok=CopySlot :: nil <-> e=false.
Proof. destruct e,f,z,w,ok; simpl; intuition discriminate. Qed.
