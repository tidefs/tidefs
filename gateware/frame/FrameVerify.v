(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* One frame at a time. An authenticated command and an ordered full-beat
   stream come from the wrapper. No host digest-done or received-length pin. *)
From Koika Require Import TypedSemantics Parsing Desugaring TypeInference CircuitSemantics.
Require FrameCheck FrameHash ReceiptMatch.
Import PrimUntyped.

Inductive reg := Hash (r:FrameHash.reg) | Command | Beats | BadHeader | BadPadding | BadSize
  | ReceiptSeen | Refused | Aborted | AbortHasDigest.
Definition width r := match r with
  | Hash h => FrameHash.width h | Command => 945 | Beats => 8 | _ => 1 end.
Definition R r := bits_t (width r).
Inductive port := VerifyIO.
(* Outputs: start-ready, beat-ready, result-valid, tag, status, digest.
   Inputs, low to high: beat, take, valid, start, reset, last, byte count,
   manifest, tag. The tag is the caller's opaque (session, operation) pair. *)
(* Join extension: outgoing ticket/stable above the Verify port. Incoming
   join/ticket/binding, receipt-valid/64-byte receipt, addressed abort. *)
Definition Sigma (_:port) : ExternalSignature := {$ bits_t 455 ~> bits_t 1726 $}.
Notation expr := (uaction unit string string reg port).
Definition literal n (x:N) : expr := USugar (UConstBits (Bits.of_N n x)).
Definition cut off n (a:expr) : expr := UUnop (UBits1 (USlice off n)) a.
Definition bit i := cut i 1.
Definition hphase := Hash FrameHash.Phase.

(* One immutable register for the manifest, tag, mode, ticket and binding.
   These fields are contiguous at [267,1212) on the sampled command bus. *)
Definition stored off n := cut off n {{ read0(Command) }}.
Definition manifest := stored 0 688.
Definition name := stored 688 128.
Definition mode := stored 816 1.
Definition ticket := stored 817 64.
Definition binding := stored 881 64.
Definition available : expr := {{
  (!(read0(BadSize) || read0(Refused) || read0(Aborted))) && (read0(hphase) == |3`d0|) }}.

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
  let field pos len := cut pos len manifest in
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
Definition with_status (continuation:expr) : expr := {{
  let fault := read0(BadSize) in
  let invalid := read0(Refused) in
  let aborted := read0(Aborted) in
  let stopped := fault || invalid || aborted in
  let join := `mode` in
  let idle := `available` in
  let ready := (!stopped) && ((read0(hphase) == |3`d1|) || (read0(hphase) == |3`d2|)) in
  let hashed := (!stopped) && (read0(hphase) == |3`d4|) in
  let verdict := if hashed then `embed (pin_value (literal 256 0)) FrameCheck.verdict` else |3`d6| in
  let stable := ((hashed && (verdict == |3`d0|)) && join) && read0(ReceiptSeen) in
  let held := stopped || stable || (hashed && ((!join) || (verdict != |3`d0|))) in
  `continuation` }}.
(* Private status word, low first: digest, code, held, ready, idle, stable,
   hashed. Only the formatter below emits an identity on the external port. *)
Definition status_word : expr := with_status {{
  let code := if aborted then |3`d7| else if invalid then |3`d6| else if fault then |3`d1|
              else if held then verdict else |3`d6| in
  let hash := if held && (hashed || (aborted && read0(AbortHasDigest))) then read0(Hash FrameHash.CV) else |256`d0| in
  hashed ++ stable ++ idle ++ ready ++ held ++ code ++ hash }}.
Definition format_offer : expr := {{
  let held := `bit 259 {{status}}` in
  let tag := if held then `name` else |128`d0| in
  let ticket := if held && `mode` then `ticket` else |64`d0| in
  ticket ++ `cut 259 4 {{status}}` ++ tag ++ `cut 0 259 {{status}}` }}.
(* In an empty slot only start-ready is asserted. Do not consult stale
   manifest, digest, or error payload registers for the idle offer. *)
Definition idle_status := Bits.of_N 264 (2^261 + 6*2^256)%N.
(* Internal control word for destructive reset or an accepted terminal result.
   Never sent to the caller. No start, beat, receipt or abort survives it. *)
Definition release_word := Bits.of_N 1726 (2^259)%N.
Definition release_slot : expr := {{
  write0(hphase, |3`d0|); write0(BadSize, Ob~0); write0(Refused, Ob~0);
  write0(Aborted, Ob~0); write0(ReceiptSeen, Ob~0) }}.
Definition capture : expr := {{
  when (`available` && `bit 258 {{sample}}`) && !(`bit 259 {{sample}}`) do
    write0(Command, `cut 267 945 {{sample}}`) }}.
Definition advance : expr := with_status {{
  let data := `cut 0 256 {{sample}}` in
  let valid := `bit 257 {{sample}}` in
  let start := `bit 258 {{sample}}` in
  let startJoin := `bit 1083 {{sample}}` in
  let newTicket := `cut 1084 64 {{sample}}` in
  let newBinding := `cut 1148 64 {{sample}}` in
  let newTag := `cut 955 128 {{sample}}` in
  let invalidStart := (newTicket == |64`d0|) == startJoin in
  let badJoin := startJoin && ((newBinding == |64`d0|) ||
    ((`cut 0 64 {{newTag}}` == |64`d0|) || (`cut 64 64 {{newTag}}` == |64`d0|))) in
  let refuse := (idle && start) && (invalidStart || badJoin) in
  let pending := (!idle) && (!held) in
  let abort := (pending && `bit 1725 {{sample}}`) && (newTag == `name`) in
  let accept := ready && valid in
  (* Beats is eight bits. Reject positions 128..255 before incrementing. *)
  let wrong := (`bit 7 {{read0(Beats)}}` || (`cut 261 6 {{sample}}` != |6`d32|)) ||
               (`bit 260 {{sample}}` != (read0(Beats) == |8`d127|)) in
  let stop := abort || refuse || (accept && wrong) in
  (* Command capture starts a new receipt lifetime, even for an identical word. *)
  let receiptBit := `ReceiptMatch.receipt_next {{idle && start}}
    {{pending && !(stop || refuse)}} {{read0(ReceiptSeen)}} {{sample}} {{join}}
    name ticket binding manifest` in
  (`advance_hash {{stop ++ (idle && start) ++ accept ++ Ob~0 ++ data}}`);
  write0(ReceiptSeen, receiptBit);
  (if abort then (write0(Aborted, Ob~1); write0(AbortHasDigest, hashed))
   else if refuse then write0(Refused, Ob~1)
   else when accept && wrong do write0(BadSize, Ob~1));
  if abort then pass
  else if idle && start then
    (write0(Beats, |8`d0|); write0(BadHeader, Ob~0); write0(BadPadding, Ob~0))
  else when accept && !wrong do
    (write0(BadHeader, `embed (pin_value {{data}}) FrameCheck.header_error`);
           write0(BadPadding, `embed (pin_value {{data}}) FrameCheck.padding_error`);
           write0(Beats, read0(Beats) + |8`d1|)) }}.
Definition sample_sig : tsig string := [("sample",bits_t 1726)].
Definition status_sig : tsig string := [("status", bits_t 264)].
Definition status_check sig := tc_action R Sigma tt sig (bits_t 264) (desugar_action tt status_word).
Definition busy_status := extract_success (status_check []) (eq_refl true <: is_success (status_check []) = true).
Definition available_check := tc_action R Sigma tt [] (bits_t 1) (desugar_action tt available).
Definition checked_available := extract_success available_check (eq_refl true <: is_success available_check = true).
Definition closed_status := TypedSyntax.If checked_available (TypedSyntax.Const (tau:=bits_t 264) idle_status) busy_status.
Definition format_check := tc_action R Sigma tt status_sig (bits_t 455) (desugar_action tt format_offer).
Definition checked_format := extract_success format_check (eq_refl true <: is_success format_check = true).
Definition checked_offer := TypedSyntax.Bind "status" closed_status checked_format.
(* Exchange exactly once. On backpressure fail the atomic rule before it can
   update any register. Reset or take releases the hold. The guard reads the
   valid bit of the very word passed to VerifyIO, not a second status test. *)
Definition offer_sig : tsig string := [("offer",bits_t 455)].
Definition reply_sig : tsig string := ("reply",bits_t 1726)::offer_sig.
Definition reply_check := tc_action R Sigma tt reply_sig (bits_t 1726) (desugar_action tt {{
  if `bit 387 {{offer}}` && !(`bit 256 {{reply}}` || `bit 259 {{reply}}`) then fail(1726)
  else if `bit 259 {{reply}}` || `bit 387 {{offer}}` then `USugar (UConstBits release_word)` else reply }}).
Definition checked_reply := extract_success reply_check (eq_refl true <: is_success reply_check = true).
Definition checked_sample := TypedSyntax.Bind "offer" checked_offer
  (TypedSyntax.Bind "reply" (TypedSyntax.ExternalCall (Sigma:=Sigma) VerifyIO (TypedSyntax.Var (MemberHd ("offer",bits_t 455) []))) checked_reply).
Definition capture_check := tc_action R Sigma tt sample_sig unit_t (desugar_action tt capture).
Definition checked_capture := extract_success capture_check (eq_refl true <: is_success capture_check = true).
Definition advance_check := tc_action R Sigma tt sample_sig unit_t (desugar_action tt advance).
Definition checked_work := extract_success advance_check (eq_refl true <: is_success advance_check = true).
Definition release_check := tc_action R Sigma tt sample_sig unit_t (desugar_action tt release_slot).
Definition checked_release := extract_success release_check (eq_refl true <: is_success release_check = true).
Definition released_check := tc_action R Sigma tt sample_sig (bits_t 1) (desugar_action tt (bit 259 {{sample}})).
Definition checked_released := extract_success released_check (eq_refl true <: is_success released_check = true).
Definition checked_advance := TypedSyntax.If checked_released checked_release checked_work.
(* One atomic scheduled rule, not three independently firing rules. *)
Definition tick := TypedSyntax.Bind "sample" checked_sample (TypedSyntax.Seq checked_capture checked_advance).
Inductive rule_id := Tick.
Definition schedule : scheduler unit rule_id := Tick |> done.
Definition rules (_:rule_id) := tick.
Definition initial r : R r := Bits.zero.
