(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One frame at a time. An authenticated command and an ordered full-beat
   stream come from the wrapper. No host digest-done or received-length pin. *)
From Koika Require Import TypedSemantics Parsing Desugaring TypeInference CircuitSemantics.
Require FrameCheck FrameHash.
Import PrimUntyped.

Inductive reg := Hash (r:FrameHash.reg) | Manifest | Tag | Beats | BadHeader | BadPadding | BadSize.
Definition width r := match r with
  | Hash h => FrameHash.width h | Manifest => 688 | Tag => 128 | Beats => 8 | _ => 1 end.
Definition R r := bits_t (width r).
Inductive port := VerifyIO.
(* Outputs: start-ready, beat-ready, result-valid, tag, status, digest.
   Inputs, low to high: beat, take, valid, start, reset, last, byte count,
   manifest, tag. The tag is the caller's opaque (session, operation) pair. *)
Definition Sigma (_:port) : ExternalSignature := {$ bits_t 390 ~> bits_t 1083 $}.
Notation expr := (uaction unit string string reg port).
Definition literal n (x:N) : expr := USugar (UConstBits (Bits.of_N n x)).
Definition cut off n (a:expr) : expr := UUnop (UBits1 (USlice off n)) a.
Definition bit i := cut i 1.
Definition hphase := Hash FrameHash.Phase.

(* Reuse the exact comparator gate trees. Reify only the combinational
   primitives they use; an unsupported primitive produces a *typechecking*
   error, never a synthesizable default value. *)
Fixpoint embed {n} (pins:FrameCheck.pin -> expr) (c:FrameCheck.wire n) : expr :=
  match c with
  | CConst x => USugar (UConstBits x)
  | CReadRegister p => pins p
  | CMux s a b => UIf (embed pins s) (embed pins a) (embed pins b)
  | CUnop (PrimTyped.Slice _ pos len) a => cut pos len (embed pins a)
  | CBinop f a b => let bin op := UBinop op (embed pins a) (embed pins b) in
    match f with
    | PrimTyped.EqBits _ neg => bin (UEq neg)
    | PrimTyped.And _ => bin (UBits2 UAnd) | PrimTyped.Or _ => bin (UBits2 UOr)
    | PrimTyped.Concat _ _ => bin (UBits2 UConcat) | PrimTyped.Plus _ => bin (UBits2 UPlus)
    | PrimTyped.Compare signed op _ => bin (UBits2 (UCompare signed op))
    | _ => USugar UErrorInAst end
  | _ => USugar UErrorInAst end.
Definition pin_value (beat:expr) p : expr :=
  let field pos len := cut pos len {{read0(Manifest)}} in
  match p with
  | FrameCheck.Beat => beat | FrameCheck.Index => cut 0 7 {{read0(Beats)}}
  | FrameCheck.Kind => field 0 16 | FrameCheck.Length => field 16 32
  | FrameCheck.Object => field 48 128 | FrameCheck.Version => field 176 64
  | FrameCheck.Ordinal => field 240 64 | FrameCheck.Dataset => field 304 128
  | FrameCheck.ExpectedHash => field 432 256 | FrameCheck.ActualHash => {{read0(Hash FrameHash.CV)}}
  | FrameCheck.Received => {{zeroExtend((read0(Beats) ++ |5`d0|), 32)}}
  | FrameCheck.HashDone => {{read0(hphase) == |3`d4|}}
  | FrameCheck.SeenHeaderError => {{read0(BadHeader)}} | FrameCheck.SeenPaddingError => {{read0(BadPadding)}}
  end.

(* The lifted hash update has exactly one free local, "bus". Both its data
   and the checker beat below are wired to the same sampled VerifyIO word.
   There is no second external callback in the hash update. *)
Definition advance_hash (hash_bus:expr) : expr :=
  UBind "bus" hash_bus (desugar_action' tt Hash (fun _ => VerifyIO) FrameHash.advance).
Definition body : expr := {{
  let fault := read0(BadSize) in
  let idle := (!fault) && (read0(hphase) == |3`d0|) in
  let ready := (!fault) && ((read0(hphase) == |3`d1|) || (read0(hphase) == |3`d2|)) in
  let held := fault || (read0(hphase) == |3`d4|) in
  let code := if fault then |3`d1| else
              if held then `embed (pin_value (literal 256 0)) FrameCheck.verdict` else |3`d6| in
  let hash := if held && !fault then read0(Hash FrameHash.CV) else |256`d0| in
  let tag := if held then read0(Tag) else |128`d0| in
  let sample := extcall VerifyIO(idle ++ ready ++ held ++ tag ++ code ++ hash) in
  let data := `cut 0 256 {{sample}}` in
  let take := `bit 256 {{sample}}` in
  let valid := `bit 257 {{sample}}` in
  let start := `bit 258 {{sample}}` in
  let reset := `bit 259 {{sample}}` in
  let accept := ready && valid in
  let wrong := (`cut 261 6 {{sample}}` != |6`d32|) ||
               (`bit 260 {{sample}}` != (read0(Beats) == |8`d127|)) in
  let stop := reset || (accept && wrong) in
  (`advance_hash {{stop ++ (idle && start) ++ accept ++ take ++ data}}`);
  if reset then write0(BadSize, Ob~0)
  else if fault then (when take do write0(BadSize, Ob~0))
  else if idle && start then
    (write0(Manifest, `cut 267 688 {{sample}}`); write0(Tag, `cut 955 128 {{sample}}`);
     write0(Beats, |8`d0|); write0(BadHeader, Ob~0); write0(BadPadding, Ob~0))
  else when accept do
    (if wrong then write0(BadSize, Ob~1)
     else (write0(BadHeader, `embed (pin_value {{data}}) FrameCheck.header_error`);
           write0(BadPadding, `embed (pin_value {{data}}) FrameCheck.padding_error`);
           write0(Beats, read0(Beats) + |8`d1|))) }}.
Definition checked := tc_rule R Sigma tt (desugar_action tt body).
Definition tick := extract_success checked (eq_refl true <: is_success checked = true).
Inductive rule_id := Tick.
Definition schedule : scheduler unit rule_id := Tick |> done.
Definition rules (_:rule_id) := tick.
Definition initial r : R r := Bits.zero.
