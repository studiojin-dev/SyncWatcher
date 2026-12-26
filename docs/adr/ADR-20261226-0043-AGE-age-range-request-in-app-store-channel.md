# ADR-20261226-0043-AGE: Age range request in the App Store channel
Status: Accepted
Date: 2026-12-26
Tags: app-store, privacy, compliance, distribution, macos, swift-bridge
TL;DR: The Mac App Store build asks once per install for the user's age range where California law appears to require it, discards the value, and never blocks the app on the answer. The GitHub build does not ask because it has no Declared Age Range entitlement.

## Context

- California AB 1043, as amended by AB 1856, requires an app developer to request an age signal when an app is downloaded and launched, from 2027-01-01. For installs before that date the request is due before 2027-07-01 if the app was updated on or after 2026-01-01. No exemption for apps without ads or data collection was found. The law also forbids requesting signals that it does not require. This is an engineering reading, not legal advice.
- Apple provides the signal through the Declared Age Range framework, available from macOS 26.0. It needs the `com.apple.developer.declared-age-range` entitlement. Automatic sharing for new California accounts needs macOS 27.3.
- Apple documents that `isEligibleForAgeFeatures` always returns `false` on macOS, while `requestAgeRange` can still be called. Apple offers no documented way for a Mac app to tell that a user is in California.
- SyncWatcher supports macOS 12 and later, has no ads, tracking or usage analytics, and has no feature that depends on age.
- Whether the entitlement is available for Developer ID distribution is not stated in the Apple documents reviewed. An app signed with a restricted entitlement that no provisioning profile authorizes is refused at launch.

## Decision

1. Only the `app_store` channel requests the age range. The GitHub build does not get the entitlement and does not call the API.
2. A request is needed when the system says so (`requiredRegulatoryFeatures`, `isEligibleForAgeFeatures`), or when all of the following hold:
   - the date is 2027-01-01 (Pacific) or later;
   - the App Store storefront is `USA`;
   - the system time zone is `America/Los_Angeles`.
3. The request runs after startup and after the first-run intro and other in-app dialogs are closed. If the app started hidden, it runs when the window comes to the front.
4. The age range is discarded inside the Swift bridge. Only an empty `age-signal-requested` file is stored in the app support directory.
5. Sharing and declining both count as an answer and end the requests for that install. An error is retried on the next launch.
6. No feature waits for the result. macOS 12 to 15 never makes a request.
7. `DeclaredAgeRange.framework` is weak-linked, and the bridge still compiles with an SDK that lacks it.

## Consequences

- Positive
  - App Store users who appear to be covered are asked, and no age data is stored, sent or used.
- Trade-offs
  - The estimate includes Pacific-time users in Washington, Oregon and Nevada, and misses Californians who use another time zone or storefront.
  - Users on macOS 12 to 15 and users of the GitHub build are not asked. GitHub may count as a covered application store under the law, so the GitHub channel stays an open question.
  - The marker file can move to another Mac through Migration Assistant or a backup restore, and that Mac would then not be asked.
- If the app gains age-dependent features, ads or analytics, this decision must be revisited.

## Alternatives Considered

1. Follow `isEligibleForAgeFeatures` only
   - Rejected: it is always `false` on macOS, so nobody would ever be asked.
2. Ask every user, or every user with a US storefront
   - Rejected: the law forbids requests that it does not require.
3. Use location services to detect California
   - Rejected: it collects more personal data than the signal itself.
4. Add the entitlement to the GitHub build now
   - Deferred: an unsupported entitlement would stop the app from launching. Check the capability's distribution channels in the App ID editor first.

## References

- [AB 1856 text](https://legiscan.com/CA/text/AB1856/id/3458545)
- [Requesting people's age range information in your app](https://developer.apple.com/documentation/declaredagerange/requesting-people-share-their-age-range-with-your-app)
- [isEligibleForAgeFeatures](https://developer.apple.com/documentation/declaredagerange/agerangeservice/iseligibleforagefeatures)
- [Declared Age Range entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.declared-age-range)
- [Age assurance Q&A](https://developer.apple.com/support/age-assurance)
- [Finding a Capability's Distribution Restrictions](https://developer.apple.com/forums/thread/721563)
