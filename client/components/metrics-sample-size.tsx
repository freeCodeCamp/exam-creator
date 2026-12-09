import { useState } from "react";
import {
  Alert,
  Button,
  Field,
  HStack,
  NumberInput,
  Stack,
  Text,
} from "@chakra-ui/react";

interface MetricsSampleSizeProps {
  sampleSize: number;
  totalAttempts: number;
  expireAt: Date;
  onResample: (sampleSize: number) => void;
}

export function MetricsSampleSize({
  sampleSize,
  totalAttempts,
  expireAt,
  onResample,
}: MetricsSampleSizeProps) {
  const [value, setValue] = useState<number>(sampleSize);

  const isValid =
    Number.isInteger(value) && value >= 1 && value <= totalAttempts;
  const canResample = isValid && value !== sampleSize;

  return (
    <Stack gap={3} mb={6}>
      <Alert.Root status="warning" borderRadius="md">
        <Alert.Indicator />
        <Alert.Content>
          <Alert.Title>Expensive query</Alert.Title>
          <Alert.Description>
            Sampling attempts is an expensive database query. Results are cached
            on the server for 2 hours per exam. Changing the sample size re-runs
            the query, and replaces the cached result for everyone.
          </Alert.Description>
        </Alert.Content>
      </Alert.Root>

      <Text color="gray.fg">
        Sampled {sampleSize} of {totalAttempts} moderated attempts. Cached until{" "}
        {expireAt.toLocaleString()}.
      </Text>

      {totalAttempts > 0 && (
        <HStack align="end" gap={3}>
          <Field.Root invalid={!isValid} maxW="230px">
            <Field.Label color="gray.fg">Sample Size [#]</Field.Label>
            <NumberInput.Root
              value={Number.isNaN(value) ? "" : String(value)}
              onValueChange={(e) => setValue(e.valueAsNumber)}
              min={1}
              max={totalAttempts}
              inputMode="numeric"
            >
              <NumberInput.Control />
              <NumberInput.Input />
            </NumberInput.Root>
            <Field.ErrorText>
              Must be a whole number from 1 to {totalAttempts}
            </Field.ErrorText>
          </Field.Root>
          <Button
            colorPalette="orange"
            variant="outline"
            disabled={!canResample}
            onClick={() => onResample(value)}
          >
            Resample
          </Button>
        </HStack>
      )}
    </Stack>
  );
}
